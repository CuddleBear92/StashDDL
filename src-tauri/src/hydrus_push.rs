//! Sending library files to Hydrus, with their tags, URLs and notes.
//!
//! The library is the queue: every finished file that hasn't been sent to
//! the target client yet is pending, so nothing is lost while Hydrus is
//! closed or the laptop is away from home; it all goes out once the client
//! is back online. For each batch of files:
//!
//! 1. Hydrus is asked what it knows about them (by SHA-256).
//! 2. Files it doesn't have are imported: straight from disk when Hydrus
//!    runs on this computer, otherwise uploaded. Files the user deleted in
//!    Hydrus are left alone.
//! 3. Tags, URLs and notes are sent for every file it has, also the ones
//!    it had already, so earlier imports get the metadata they lack.
//!
//! Work goes one file at a time and slows down when Hydrus answers slowly.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use r2d2_sqlite::rusqlite::params;
use serde_json::Value;

use crate::core::Core;
use crate::error::{Error, Result};
use crate::hydrus::{Api, FileState, HydrusClient};
use crate::sites::{Post, SiteId, DM_PREFIX};

/// Bump when the tags/URLs/notes/dates sent for a file change, so files
/// sent before get the new mapping. 2: modified times per domain.
/// 3: the `embed description` note.
pub const META_VERSION: i64 = 3;
/// Files per round (fewer while Hydrus is busy).
const BATCH: usize = 25;
const BATCH_BUSY: usize = 5;
/// Hydrus's default local tag service, "my tags".
const MY_TAGS: &str = "6c6f63616c2074616773";
/// Archives: extracted, and the media inside sent instead.
const ARCHIVE_EXTS: &[&str] = &["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "lzh"];

/// Where files go: a post's own pick, else its creator's, else the
/// site's default, else the default client (when sending is on).
#[derive(Debug, Clone, Default)]
pub struct Targets {
    clients: Vec<HydrusClient>,
    global: Vec<String>,
    sites: std::collections::BTreeMap<String, Vec<String>>,
    /// (site, service, creator id) → clients
    creators: HashMap<(String, String, String), Vec<String>>,
    /// (service, post id) → clients
    posts: HashMap<(String, String), Vec<String>>,
}

/// Where a file's clients come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TargetSource {
    Post,
    Creator,
    Site,
    Default,
    None,
}

impl Targets {
    pub fn load(core: &Core) -> Targets {
        let h = core.settings().hydrus;
        let mut t = Targets {
            global: if h.always_push && h.clients.iter().any(|c| c.id == h.default_client) {
                vec![h.default_client.clone()]
            } else {
                Vec::new()
            },
            sites: h.site_clients.clone(),
            clients: h.clients,
            ..Default::default()
        };
        if t.clients.is_empty() {
            return t;
        }
        let rows: Vec<(String, String, String, String, String)> = core
            .db
            .conn()
            .ok()
            .and_then(|conn| {
                let mut st = conn
                    .prepare(
                        "SELECT site, service, creator_id, post_id, clients FROM hydrus_targets",
                    )
                    .ok()?;
                let rows = st
                    .query_map([], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                    })
                    .ok()?
                    .flatten()
                    .collect();
                Some(rows)
            })
            .unwrap_or_default();
        for (site, service, creator_id, post_id, clients) in rows {
            let ids: Vec<String> = serde_json::from_str(&clients).unwrap_or_default();
            let ids: Vec<String> = ids
                .into_iter()
                .filter(|id| t.clients.iter().any(|c| &c.id == id))
                .collect();
            if post_id.is_empty() {
                t.creators.insert((site, service, creator_id), ids);
            } else {
                t.posts.insert((service, post_id), ids);
            }
        }
        t
    }

    /// The client ids a post's files go to, and why.
    pub fn resolve(
        &self,
        site: &str,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> (&[String], TargetSource) {
        if let Some(v) = self.posts.get(&(service.to_string(), post_id.to_string())) {
            return (v, TargetSource::Post);
        }
        self.for_creator(site, service, creator_id)
    }

    /// A creator's clients (no post pick), and why.
    pub fn for_creator(
        &self,
        site: &str,
        service: &str,
        creator_id: &str,
    ) -> (&[String], TargetSource) {
        let key = (
            site.to_string(),
            service.to_string(),
            creator_id.to_string(),
        );
        if let Some(v) = self.creators.get(&key) {
            return (v, TargetSource::Creator);
        }
        if let Some(v) = self.sites.get(site) {
            return (v, TargetSource::Site);
        }
        if !self.global.is_empty() {
            return (&self.global, TargetSource::Default);
        }
        (&[], TargetSource::None)
    }

    pub fn ids(&self, site: &str, service: &str, creator_id: &str, post_id: &str) -> &[String] {
        self.resolve(site, service, creator_id, post_id).0
    }

    pub fn clients(
        &self,
        site: &str,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Vec<HydrusClient> {
        let ids = self.ids(site, service, creator_id, post_id);
        self.clients
            .iter()
            .filter(|c| ids.contains(&c.id))
            .cloned()
            .collect()
    }

    /// Whether anything goes to this client.
    pub fn uses(&self, id: &str) -> bool {
        let id = id.to_string();
        self.global.contains(&id)
            || self.sites.values().any(|v| v.contains(&id))
            || self.creators.values().any(|v| v.contains(&id))
            || self.posts.values().any(|v| v.contains(&id))
    }

    /// Clients that something goes to, in settings order.
    pub fn used_clients(&self) -> Vec<HydrusClient> {
        self.clients
            .iter()
            .filter(|c| self.uses(&c.id))
            .cloned()
            .collect()
    }
}

/// The Hydrus clients a post's files go to.
pub fn targets_for(
    core: &Core,
    site: &str,
    service: &str,
    creator_id: &str,
    post_id: &str,
) -> Vec<HydrusClient> {
    Targets::load(core).clients(site, service, creator_id, post_id)
}

/// A creator's (post id "") or a post's own pick.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetPick {
    pub site: String,
    pub service: String,
    pub creator_id: String,
    pub post_id: String,
    pub clients: Vec<String>,
}

pub fn picks(core: &Core) -> Result<Vec<TargetPick>> {
    let conn = core.db.conn()?;
    let mut st = conn.prepare(
        "SELECT site, service, creator_id, post_id, clients FROM hydrus_targets ORDER BY site, service, creator_id, post_id",
    )?;
    let rows = st
        .query_map([], |r| {
            Ok(TargetPick {
                site: r.get(0)?,
                service: r.get(1)?,
                creator_id: r.get(2)?,
                post_id: r.get(3)?,
                clients: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn save_pick(
    conn: &r2d2_sqlite::rusqlite::Connection,
    site: &str,
    service: &str,
    creator_id: &str,
    post_id: &str,
    clients: Option<&[String]>,
) -> Result<()> {
    match clients {
        None => conn.execute(
            "DELETE FROM hydrus_targets WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
            params![site, service, creator_id, post_id],
        )?,
        Some(ids) => conn.execute(
            "INSERT INTO hydrus_targets (site, service, creator_id, post_id, clients, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(site, service, creator_id, post_id) DO UPDATE SET clients = excluded.clients,
               updated_at = excluded.updated_at",
            params![site, service, creator_id, post_id, serde_json::to_string(ids)?, now()],
        )?,
    };
    Ok(())
}

/// Sibling pairs (`bad` -> `good`) for every creator in My creators: each
/// linked site's `<service> id:<id>` and every name the creator goes by
/// lead to one `creator:<name>` (their name in Hydrus, else the row's).
pub fn creator_siblings(core: &Core) -> Result<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen = HashSet::new();
    let managed: Vec<_> = core
        .managed_creators()?
        .into_iter()
        .map(|c| {
            let own = creator_tags(core, c.site.as_str(), &c.service, &c.creator_id);
            (c, own)
        })
        .collect();
    let conn = core.db.conn()?;
    let mut names = conn.prepare_cached(
        "SELECT name, display_name FROM creators WHERE site = ?1 AND service = ?2 AND id = ?3",
    )?;
    for (c, own) in managed {
        let target_name = own.hydrus_name.clone().unwrap_or_else(|| c.name.clone());
        let Some(good) = clean_tag(&format!("creator:{target_name}")) else {
            continue;
        };
        let mut bad: Vec<String> = Vec::new();
        for m in &c.sites {
            bad.push(format!("{} id:{}", c.service, m.creator_id));
            if let Ok((n, d)) = names
                .query_row(params![m.site.as_str(), c.service, m.creator_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })
            {
                for n in [Some(n), d].into_iter().flatten() {
                    if n != m.creator_id {
                        bad.push(format!("creator:{n}"));
                    }
                }
            }
        }
        if own.hydrus_name.is_some() {
            bad.push(format!("creator:{}", c.name));
        }
        for b in bad.iter().filter_map(|b| clean_tag(b)) {
            if b != good && seen.insert(b.clone()) {
                out.push((b, good.clone()));
            }
        }
    }
    Ok(out)
}

/// The siblings as Hydrus imports them from a .txt (tags → manage tag
/// siblings → import): the worse tag, then the better, line by line, as in
/// `kemono.party_siblings.txt`.
pub fn siblings_txt(pairs: &[(String, String)]) -> String {
    let mut s = String::new();
    for (bad, good) in pairs {
        s.push_str(bad);
        s.push('\n');
        s.push_str(good);
        s.push('\n');
    }
    s
}

/// A client's tag service or tag rules changed: its files get their tags
/// again (Hydrus keeps the ones sent before; nothing is removed).
pub fn tag_rules_changed(
    core: &Core,
    old: &crate::hydrus::HydrusSettings,
    new: &crate::hydrus::HydrusSettings,
) {
    let Ok(conn) = core.db.conn() else { return };
    for c in &new.clients {
        let before = old.clients.iter().find(|o| o.id == c.id);
        if before.is_some_and(|o| {
            o.tag_service != c.tag_service
                || o.tag_rules != c.tag_rules
                || o.file_domains != c.file_domains
                || o.presets != c.presets
        }) {
            let _ = conn.execute(
                "UPDATE hydrus_sync SET meta_version = 0 WHERE client_id = ?1 AND state = 'done'",
                [&c.id],
            );
            core.hydrus.push_wake.notify_one();
        }
    }
}

/// A creator's own tag options for Hydrus.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreatorTags {
    /// Client id -> tag service key, over the client's own.
    pub tag_services: std::collections::BTreeMap<String, String>,
    /// Added to every file of theirs.
    pub extra_tags: Vec<String>,
    /// Their name in Hydrus (`creator:<name>`), when not the site's: also
    /// the name their siblings lead to.
    pub hydrus_name: Option<String>,
    /// Client id -> config id ("default": the client's default config),
    /// over the configs picked by site and service.
    pub presets: std::collections::BTreeMap<String, String>,
}

/// The configs a file goes through in a client: the creator's pick, else
/// the configs for its site and service (all of them when several fit),
/// else the default. Each as the client with that config's file domains,
/// tag service and tag rules.
pub fn configs_for(c: &HydrusClient, own: &CreatorTags, site: &str, service: &str) -> Vec<HydrusClient> {
    let base = HydrusClient {
        presets: Vec::new(),
        ..c.clone()
    };
    let apply = |p: &crate::hydrus::HydrusPreset| {
        let mut x = base.clone();
        if !p.file_domains.is_empty() {
            x.file_domains = p.file_domains.clone();
        }
        if !p.tag_service.is_empty() {
            x.tag_service = p.tag_service.clone();
        }
        x.tag_rules = p.tag_rules.clone();
        x.page = p.page;
        x.page_name = p.page_name.clone();
        x
    };
    match own.presets.get(&c.id).map(String::as_str) {
        Some("default") => return vec![base],
        Some(id) => {
            if let Some(p) = c.presets.iter().find(|p| p.id == id) {
                return vec![apply(p)];
            }
        }
        None => {}
    }
    let picked: Vec<HydrusClient> = c
        .presets
        .iter()
        .filter(|p| p.matches(site, service))
        .map(apply)
        .collect();
    if picked.is_empty() {
        vec![base]
    } else {
        picked
    }
}

/// Hydrus's own "my files" domain.
const MY_FILES: &str = "6c6f63616c2066696c6573";

/// The file domains a file goes into: those of all its configs (a config
/// without any: Hydrus's default, "my files"). Empty: Hydrus's default.
fn domains_of(configs: &[HydrusClient]) -> Vec<String> {
    if configs.iter().all(|x| x.file_domains.is_empty()) {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for x in configs {
        let list: Vec<String> = if x.file_domains.is_empty() {
            vec![MY_FILES.to_string()]
        } else {
            x.file_domains.clone()
        };
        for d in list {
            if !out.contains(&d) {
                out.push(d);
            }
        }
    }
    out
}

pub fn creator_tags(core: &Core, site: &str, service: &str, creator_id: &str) -> CreatorTags {
    let Ok(conn) = core.db.conn() else {
        return CreatorTags::default();
    };
    conn.query_row(
        "SELECT tag_services, extra_tags, hydrus_name, presets FROM hydrus_creator_tags WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
        params![site, service, creator_id],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        },
    )
    .map(|(s, t, n, p)| CreatorTags {
        tag_services: serde_json::from_str(&s).unwrap_or_default(),
        extra_tags: serde_json::from_str(&t).unwrap_or_default(),
        hydrus_name: n,
        presets: p.and_then(|p| serde_json::from_str(&p).ok()).unwrap_or_default(),
    })
    .unwrap_or_default()
}

/// Save a creator's tag options on each of its linked sites; files already
/// sent get their tags again.
pub fn set_creator_tags(
    core: &Core,
    site: SiteId,
    service: &str,
    creator_id: &str,
    mut opts: CreatorTags,
) -> Result<()> {
    opts.tag_services.retain(|_, v| !v.trim().is_empty());
    opts.presets.retain(|_, v| !v.trim().is_empty());
    opts.hydrus_name = opts
        .hydrus_name
        .as_deref()
        .map(|n| n.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|n| !n.is_empty());
    let mut seen = HashSet::new();
    opts.extra_tags = opts
        .extra_tags
        .iter()
        .filter_map(|t| clean_tag(t))
        .filter(|t| seen.insert(t.clone()))
        .collect();
    let group = core.creator_group(site, service, creator_id)?;
    let mut conn = core.db.conn()?;
    let tx = conn.transaction()?;
    for (s, id) in &group {
        if opts == CreatorTags::default() {
            tx.execute(
                "DELETE FROM hydrus_creator_tags WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                params![s.as_str(), service, id],
            )?;
        } else {
            tx.execute(
                "INSERT INTO hydrus_creator_tags (site, service, creator_id, tag_services, extra_tags, hydrus_name, presets, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(site, service, creator_id) DO UPDATE SET tag_services = excluded.tag_services,
                   extra_tags = excluded.extra_tags, hydrus_name = excluded.hydrus_name,
                   presets = excluded.presets, updated_at = excluded.updated_at",
                params![
                    s.as_str(),
                    service,
                    id,
                    serde_json::to_string(&opts.tag_services)?,
                    serde_json::to_string(&opts.extra_tags)?,
                    opts.hydrus_name,
                    serde_json::to_string(&opts.presets)?,
                    now()
                ],
            )?;
        }
        tx.execute(
            "UPDATE hydrus_sync SET meta_version = 0 WHERE state = 'done' AND library_id IN
               (SELECT id FROM library_files WHERE site = ?1 AND service = ?2 AND creator_id = ?3)",
            params![s.as_str(), service, id],
        )?;
    }
    tx.commit()?;
    core.hydrus.push_wake.notify_one();
    Ok(())
}

/// Set (or with `None`, clear) a creator's own clients, on each of its
/// linked sites.
pub fn set_creator_pick(
    core: &Core,
    site: SiteId,
    service: &str,
    creator_id: &str,
    clients: Option<Vec<String>>,
) -> Result<()> {
    let group = core.creator_group(site, service, creator_id)?;
    {
        let mut conn = core.db.conn()?;
        let tx = conn.transaction()?;
        for (s, id) in &group {
            save_pick(&tx, s.as_str(), service, id, "", clients.as_deref())?;
        }
        tx.commit()?;
    }
    targets_changed(core);
    Ok(())
}

/// Set (or clear) one post's own clients.
pub fn set_post_pick(
    core: &Core,
    site: SiteId,
    service: &str,
    creator_id: &str,
    post_id: &str,
    clients: Option<Vec<String>>,
) -> Result<()> {
    if post_id.is_empty() {
        return Err(Error::Other("no post".into()));
    }
    {
        let conn = core.db.conn()?;
        // One pick per post, whichever site it was set on.
        conn.execute(
            "DELETE FROM hydrus_targets WHERE service = ?1 AND post_id = ?2",
            params![service, post_id],
        )?;
        if clients.is_some() {
            save_pick(
                &conn,
                site.as_str(),
                service,
                creator_id,
                post_id,
                clients.as_deref(),
            )?;
        }
    }
    targets_changed(core);
    Ok(())
}

/// A client's files of one creator.
#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientCounts {
    pub client_id: String,
    pub sent: i64,
    pub waiting: i64,
    /// Deleted in Hydrus, archives, files not on disk.
    pub not_sent: i64,
}

/// Where a creator's files go, and how far along each client is.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatorHydrus {
    pub site: String,
    pub service: String,
    pub creator_id: String,
    pub clients: Vec<String>,
    pub source: TargetSource,
    /// Posts of this creator with their own pick.
    pub post_picks: i64,
    pub counts: Vec<ClientCounts>,
}

/// Every creator in the library or with a pick: its clients and counts.
pub fn creator_overview(core: &Core) -> Result<Vec<CreatorHydrus>> {
    let targets = Targets::load(core);
    let clients = core.settings().hydrus.clients;
    type Key = (String, String, String);
    // creator → client → (sent, not sent, total)
    let mut per: HashMap<Key, HashMap<String, (i64, i64, i64)>> = HashMap::new();
    let conn = core.db.conn()?;
    for c in &clients {
        let mut st = conn.prepare_cached(
            "SELECT l.site, l.service, l.creator_id,
                    SUM(s.state = 'done'), SUM(s.state IN ('skipped', 'deleted')), COUNT(*)
             FROM library_files l
             LEFT JOIN hydrus_sync s ON s.client_id = ?1 AND s.library_id = l.id
             WHERE l.quality IS NULL
             GROUP BY l.site, l.service, l.creator_id",
        )?;
        let rows = st.query_map([&c.id], |r| {
            Ok((
                (
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ),
                r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                r.get::<_, i64>(5)?,
            ))
        })?;
        for row in rows {
            let (k, sent, not_sent, total) = row?;
            per.entry(k)
                .or_default()
                .insert(c.id.clone(), (sent, not_sent, total));
        }
    }
    drop(conn);
    let mut post_picks: HashMap<Key, i64> = HashMap::new();
    let mut keys: HashSet<Key> = per.keys().cloned().collect();
    for p in picks(core)? {
        let k = (p.site, p.service, p.creator_id);
        if !p.post_id.is_empty() {
            *post_picks.entry(k.clone()).or_default() += 1;
        }
        keys.insert(k);
    }
    let mut out: Vec<CreatorHydrus> = keys
        .into_iter()
        .map(|k| {
            let (ids, source) = targets.for_creator(&k.0, &k.1, &k.2);
            let counts = ids
                .iter()
                .map(|id| {
                    let (sent, not_sent, total) = per
                        .get(&k)
                        .and_then(|m| m.get(id))
                        .copied()
                        .unwrap_or_default();
                    ClientCounts {
                        client_id: id.clone(),
                        sent,
                        not_sent,
                        waiting: (total - sent - not_sent).max(0),
                    }
                })
                .collect();
            CreatorHydrus {
                clients: ids.to_vec(),
                source,
                post_picks: post_picks.get(&k).copied().unwrap_or(0),
                counts,
                site: k.0,
                service: k.1,
                creator_id: k.2,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        (&a.site, &a.service, &a.creator_id).cmp(&(&b.site, &b.service, &b.creator_id))
    });
    Ok(out)
}

/// A post's metadata changed (title, tags, text, dates, an earlier
/// version found): its files that were sent get their tags, notes and
/// dates again. Tags and notes the user added in Hydrus are kept, since
/// nothing is removed there.
pub fn post_changed(core: &Core, p: &Post) {
    let Ok(conn) = core.db.conn() else { return };
    let n = conn
        .execute(
            "UPDATE hydrus_sync SET meta_version = 0
             WHERE state = 'done' AND library_id IN (
               SELECT id FROM library_files
               WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4)",
            params![p.site.as_str(), p.service, p.creator_id, p.id],
        )
        .unwrap_or(0);
    if n > 0 {
        core.hydrus.push_wake.notify_one();
    }
}

/// After a change to where files go: files passed over for a client are
/// looked at again.
pub fn targets_changed(core: &Core) {
    if let Ok(conn) = core.db.conn() {
        let _ = conn.execute("DELETE FROM hydrus_sync WHERE state = 'other'", []);
    }
    core.hydrus.push_wake.notify_one();
}

/// Before a download: whether the Hydrus clients it goes to have the file
/// already (`Error::InHydrus`) or the user deleted it there
/// (`Error::DeletedInHydrus`, when that means "skip"). Uses what is known
/// from earlier lookups, and asks clients that are online. A client that
/// can't be asked doesn't hold the download up.
#[allow(clippy::too_many_arguments)]
pub async fn precheck(
    core: &Core,
    site: &str,
    service: &str,
    creator_id: &str,
    post_id: &str,
    sha256: Option<&str>,
    md5: Option<&str>,
    url: Option<&str>,
) -> Option<Error> {
    let sha256 = sha256
        .filter(|h| h.len() == 64)
        .map(str::to_ascii_lowercase);
    let md5 = md5.filter(|h| h.len() == 32).map(str::to_ascii_lowercase);
    let url = url.filter(|u| (u.starts_with("https://") || u.starts_with("http://"))
        && crate::external::detect(u) != Some(crate::external::Host::Filen));
    if sha256.is_none() && md5.is_none() && url.is_none() {
        return None;
    }
    let mut targets = targets_for(core, site, service, creator_id, post_id);
    // No client receives this file: with "check every client" on, any
    // enabled client that has it is enough.
    let any = targets.is_empty() && core.settings().hydrus.check_all_clients;
    if any {
        targets = core.settings().hydrus.clients.into_iter().filter(|c| c.enabled).collect();
    }
    if targets.is_empty() {
        return None;
    }
    if sha256.is_none() && md5.is_none() {
        return precheck_url(core, &targets, url?, any).await;
    }
    // An archive whose images and videos Hydrus has (from another post).
    if let Some(h) = sha256.as_deref() {
        let ids: Vec<String> = targets.iter().map(|c| c.id.clone()).collect();
        if archive_in_hydrus(core, h, &ids) {
            return Some(Error::InHydrus(h.to_string()));
        }
    }
    let mut found: Vec<(&'static str, String, String)> = Vec::new(); // (state, sha, client)
    for c in &targets {
        let cached = sha256.as_deref().and_then(|h| known_state(core, &c.id, h));
        let state = match cached {
            Some(s) if s.0 != "absent" => Some(s),
            _ if core.hydrus.is_online(&c.id) => {
                let Ok(api) = Api::for_core(core, c) else { return None };
                let r = match (&sha256, &md5) {
                    (Some(h), _) => api.file_states(std::slice::from_ref(h)).await,
                    (None, Some(m)) => api.file_states_md5(std::slice::from_ref(m)).await,
                    _ => return None,
                };
                let states = match r {
                    Ok(s) => s,
                    Err(_) if any => continue,
                    Err(_) => return None,
                };
                let _ = record_states(core, &c.id, &states);
                states
                    .into_iter()
                    .find(|s| s.hash.len() == 64)
                    .map(|s| (s.state, s.hash))
            }
            _ => None,
        };
        match state {
            Some((st, h)) if st != "absent" => found.push((st, h, c.name.clone())),
            _ if any => {}
            // One target lacks it: it has to be downloaded.
            _ => return None,
        }
    }
    verdict(core, found, any)
}

/// What the clients' answers mean: in Hydrus (every target has it, or with
/// `any` one client does), deleted there, or to be downloaded.
fn verdict(core: &Core, found: Vec<(&'static str, String, String)>, any: bool) -> Option<Error> {
    if any {
        if let Some(f) = found.iter().find(|f| f.0 == "present") {
            return Some(Error::InHydrus(f.1.clone()));
        }
    }
    let sha = found.first()?.1.clone();
    if found.iter().all(|f| f.0 == "present") {
        return Some(Error::InHydrus(sha));
    }
    if core.settings().hydrus.skip_deleted {
        if let Some(f) = found.iter().find(|f| f.0 != "present") {
            return Some(Error::DeletedInHydrus(sha, f.2.clone()));
        }
    }
    None
}

/// No hash known (a file on another host): whether Hydrus has a file from
/// this URL, as its own downloaders or StashDDL told it.
async fn precheck_url(core: &Core, targets: &[HydrusClient], url: &str, any: bool) -> Option<Error> {
    let mut found: Vec<(&'static str, String, String)> = Vec::new();
    for c in targets {
        if !core.hydrus.is_online(&c.id) {
            if any {
                continue;
            }
            return None;
        }
        let api = Api::for_core(core, c).ok()?;
        let Ok(files) = api.url_files(url).await else {
            if any {
                continue;
            }
            return None;
        };
        let hit = files
            .iter()
            .find(|(st, _)| *st == 1 || *st == 2)
            .map(|(_, h)| ("present", h.clone()))
            .or_else(|| {
                files
                    .iter()
                    .find(|(st, _)| *st == 3)
                    .map(|(_, h)| ("deleted", h.clone()))
            });
        match hit {
            Some((st, h)) => {
                let _ = record_states(
                    core,
                    &c.id,
                    &[FileState {
                        hash: h.clone(),
                        state: st,
                        ext: None,
                    }],
                );
                found.push((st, h, c.name.clone()));
            }
            None if any => {}
            None => return None,
        }
    }
    verdict(core, found, any)
}

fn known_state(core: &Core, client_id: &str, sha: &str) -> Option<(&'static str, String)> {
    let st: String = core
        .db
        .conn()
        .ok()?
        .query_row(
            "SELECT state FROM hydrus_files WHERE client_id = ?1 AND sha256 = ?2",
            params![client_id, sha],
            |r| r.get(0),
        )
        .ok()?;
    let st = match st.as_str() {
        "present" => "present",
        "trashed" => "trashed",
        "deleted" => "deleted",
        _ => "absent",
    };
    Some((st, sha.to_string()))
}

#[derive(Debug, Clone)]
struct Row {
    id: i64,
    site: String,
    service: String,
    creator_id: String,
    post_id: String,
    url: String,
    dest: String,
    name: String,
    sha256: Option<String>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

const SEND_CANDIDATES: &str = "FROM library_files l
    LEFT JOIN hydrus_sync s ON s.client_id = ?1 AND s.library_id = l.id
    WHERE l.quality IS NULL
      AND (s.library_id IS NULL
           OR (s.state = 'retry' AND s.next_attempt_at <= ?2)
           OR (s.state = 'done' AND s.meta_version < ?3))";

fn send_plan(core: &Core, targets: &Targets, client_id: &str) -> Result<u64> {
    let conn = core.db.conn()?;
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT l.site, l.service, l.creator_id, l.post_id {SEND_CANDIDATES}"
    ))?;
    let mut rows = stmt.query(params![client_id, now(), META_VERSION])?;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        let site: String = row.get(0)?;
        let service: String = row.get(1)?;
        let creator: String = row.get(2)?;
        let post: String = row.get(3)?;
        if targets.ids(&site, &service, &creator, &post).iter().any(|id| id == client_id) {
            count += 1;
        }
    }
    Ok(count)
}

/// Library files waiting for a client: never sent, due for another try,
/// or sent with an older mapping. Lower-quality stand-ins wait for the
/// original. Files that go to other clients are marked so they're passed
/// over until the picks change.
fn pending(core: &Core, targets: &Targets, client_id: &str, limit: usize) -> Result<Vec<Row>> {
    const PAGE: i64 = 500;
    let mut out = Vec::new();
    loop {
        let rows = {
            let conn = core.db.conn()?;
            let mut st = conn.prepare_cached(&format!(
                "SELECT l.id, l.site, l.service, l.creator_id, l.post_id, l.url, l.dest, l.name, l.sha256
                 {SEND_CANDIDATES} ORDER BY l.id LIMIT ?4"
            ))?;
            let rows = st
                .query_map(params![client_id, now(), META_VERSION, PAGE], |r| {
                    Ok(Row {
                        id: r.get(0)?,
                        site: r.get(1)?,
                        service: r.get(2)?,
                        creator_id: r.get(3)?,
                        post_id: r.get(4)?,
                        url: r.get(5)?,
                        dest: r.get(6)?,
                        name: r.get(7)?,
                        sha256: r.get(8)?,
                    })
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            rows
        };
        let full_page = rows.len() as i64 == PAGE;
        let mut others = Vec::new();
        for r in rows {
            let goes_here = targets
                .ids(&r.site, &r.service, &r.creator_id, &r.post_id)
                .iter()
                .any(|id| id == client_id);
            if !goes_here {
                others.push(r.id);
            } else if out.len() < limit {
                out.push(r);
            }
        }
        if !others.is_empty() {
            let mut conn = core.db.conn()?;
            let tx = conn.transaction()?;
            for id in &others {
                tx.execute(
                    "INSERT INTO hydrus_sync (client_id, library_id, state, meta_version, attempts, next_attempt_at, error, updated_at)
                     VALUES (?1, ?2, 'other', 0, 0, 0, NULL, ?3)
                     ON CONFLICT(client_id, library_id) DO UPDATE SET state = 'other', updated_at = excluded.updated_at",
                    params![client_id, id, now()],
                )?;
            }
            tx.commit()?;
        }
        // Keep looking while this page was all for other clients.
        if out.len() >= limit || others.is_empty() || !full_page {
            return Ok(out);
        }
    }
}

/// `(waiting, synced)` for a client.
fn counts(core: &Core, client_id: &str) -> Result<(i64, i64)> {
    let conn = core.db.conn()?;
    let waiting: i64 = conn.query_row(
        "SELECT COUNT(*) FROM library_files l
         LEFT JOIN hydrus_sync s ON s.client_id = ?1 AND s.library_id = l.id
         WHERE l.quality IS NULL
           AND (s.library_id IS NULL OR s.state = 'retry'
                OR (s.state = 'done' AND s.meta_version < ?2))",
        params![client_id, META_VERSION],
        |r| r.get(0),
    )?;
    let synced: i64 = conn.query_row(
        "SELECT COUNT(*) FROM hydrus_sync WHERE client_id = ?1 AND state = 'done'",
        [client_id],
        |r| r.get(0),
    )?;
    Ok((waiting, synced))
}

fn mark(core: &Core, client_id: &str, id: i64, state: &str, error: Option<&str>) -> Result<()> {
    let meta = if state == "done" { META_VERSION } else { 0 };
    core.db.conn()?.execute(
        "INSERT INTO hydrus_sync (client_id, library_id, state, meta_version, attempts, next_attempt_at, error, updated_at)
         VALUES (?1, ?2, ?3, ?4, 0, 0, ?5, ?6)
         ON CONFLICT(client_id, library_id) DO UPDATE SET state = excluded.state,
           meta_version = excluded.meta_version, attempts = 0, next_attempt_at = 0,
           error = excluded.error, updated_at = excluded.updated_at",
        params![client_id, id, state, meta, error, now()],
    )?;
    Ok(())
}

/// Try again later, waiting longer after each failure (up to six hours).
fn retry_later(core: &Core, client_id: &str, id: i64, error: &str) -> Result<()> {
    let conn = core.db.conn()?;
    let attempts: i64 = conn
        .query_row(
            "SELECT attempts FROM hydrus_sync WHERE client_id = ?1 AND library_id = ?2",
            params![client_id, id],
            |r| r.get(0),
        )
        .unwrap_or(0)
        + 1;
    let wait = (60 * attempts * attempts).min(6 * 3600);
    conn.execute(
        "INSERT INTO hydrus_sync (client_id, library_id, state, attempts, next_attempt_at, error, updated_at)
         VALUES (?1, ?2, 'retry', ?3, ?4, ?5, ?6)
         ON CONFLICT(client_id, library_id) DO UPDATE SET state = 'retry', attempts = excluded.attempts,
           next_attempt_at = excluded.next_attempt_at, error = excluded.error, updated_at = excluded.updated_at",
        params![client_id, id, attempts, now() + wait, error, now()],
    )?;
    Ok(())
}

pub(crate) fn record_states(core: &Core, client_id: &str, states: &[FileState]) -> Result<()> {
    let conn = core.db.conn()?;
    let t = now();
    // Lookups by MD5 name unknown files by that MD5: only SHA-256 keys.
    for s in states.iter().filter(|s| s.hash.len() == 64) {
        conn.execute(
            "INSERT INTO hydrus_files (client_id, sha256, state, ext, checked_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(client_id, sha256) DO UPDATE SET state = excluded.state,
               ext = COALESCE(excluded.ext, ext), checked_at = excluded.checked_at",
            params![client_id, s.hash, s.state, s.ext, t],
        )?;
    }
    Ok(())
}

/// Archives aren't sent as they are (the media inside is) nor cleaned up.
pub(crate) fn is_archive(path: &str) -> bool {
    ARCHIVE_EXTS.contains(&ext_of(path).as_str()) || crate::extract::is_archive(Path::new(path))
}

fn ext_of(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub(crate) fn sha256_file(path: &str) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Hydrus can read StashDDL's files itself when it runs on this computer.
fn is_local(url: &str) -> bool {
    url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.trim_matches(['[', ']']).to_ascii_lowercase())
        })
        .is_some_and(|h| h == "localhost" || h == "::1" || h.starts_with("127."))
}

// ---- the mapping ----------------------------------------------------------------

/// Tags as Hydrus stores them: lower case, single spaces, no leading `-`
/// (which Hydrus reads as "not").
fn clean_tag(t: &str) -> Option<String> {
    let t = t
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let t = t.trim_start_matches('-').trim().to_string();
    // "title: x" -> "title:x"
    let t = match t.split_once(':') {
        Some((ns, rest)) => format!("{}:{}", ns.trim(), rest.trim()),
        None => t,
    };
    // A tag can't start with ':' or be only a namespace.
    if t.is_empty() || t.starts_with(':') || t.ends_with(':') {
        return None;
    }
    Some(t.chars().take(1024).collect())
}

/// A page number written in a file name: "033.jpg", "page 33", "pg_33",
/// "comic - page33". Never from the file's place in the post, since comics
/// come out in parts (the first file of a post can be page 33).
pub fn page_from_name(name: &str) -> Option<u32> {
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .trim();
    if !stem.is_empty() && stem.len() <= 4 && stem.chars().all(|c| c.is_ascii_digit()) {
        return stem.parse().ok().filter(|n| *n > 0);
    }
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:^|[^a-z])(?:page|pg)[\s_.\-#]*0*(\d{1,4})(?:$|[^0-9])").unwrap()
    });
    re.captures(stem)
        .and_then(|c| c[1].parse().ok())
        .filter(|n| *n > 0)
}

/// The post on the service it was first published on, where the address
/// can be built from the ids.
pub fn original_post_url(service: &str, creator_id: &str, post_id: &str) -> Option<String> {
    if post_id.starts_with(DM_PREFIX) {
        return None;
    }
    let u = match service {
        "patreon" => format!("https://www.patreon.com/posts/{post_id}"),
        "fanbox" => format!("https://www.pixiv.net/fanbox/creator/{creator_id}/post/{post_id}"),
        "fantia" => format!("https://fantia.jp/posts/{post_id}"),
        "subscribestar" => format!("https://subscribestar.adult/posts/{post_id}"),
        "gumroad" => format!("https://gumroad.com/l/{post_id}"),
        "boosty" => format!("https://boosty.to/{creator_id}/posts/{post_id}"),
        "afdian" => format!("https://afdian.com/p/{post_id}"),
        "dlsite" => format!("https://www.dlsite.com/home/work/=/product_id/{post_id}.html"),
        "fansly" => format!("https://fansly.com/post/{post_id}"),
        "onlyfans" => format!("https://onlyfans.com/{post_id}/{creator_id}"),
        _ => return None,
    };
    Some(u)
}

/// Tags for a file, following the PTR tag guidelines and the Kemono &
/// Coomer Hydrus downloader:
/// - `<service> id:<creator id>` (e.g. `patreon id:43543630`), the stable
///   creator tag; names come from siblings to `creator:`
/// - `creator:<name>`
/// - `title:<post title>`
/// - the post's own tags, unnamespaced
/// - `filename:<name without extension>`
/// - `page:<n>` when the file name gives one
#[cfg(test)]
pub fn tags_for(
    service: &str,
    creator_id: &str,
    creator_name: Option<&str>,
    post: Option<&Post>,
    file_name: &str,
) -> Vec<String> {
    kinded_tags(service, creator_id, creator_name, post, file_name)
        .into_iter()
        .map(|(_, t)| t)
        .collect()
}

/// `tags_for`, each with its kind (`crate::hydrus::TAG_KINDS`).
pub fn kinded_tags(
    service: &str,
    creator_id: &str,
    creator_name: Option<&str>,
    post: Option<&Post>,
    file_name: &str,
) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = Vec::new();
    let mut add = |kind: &'static str, t: String| {
        if let Some(t) = clean_tag(&t) {
            if !out.iter().any(|x| x.1 == t) {
                out.push((kind, t));
            }
        }
    };
    add("creator id", format!("{service} id:{creator_id}"));
    if let Some(name) = creator_name.filter(|n| !n.trim().is_empty() && *n != creator_id) {
        add("creator", format!("creator:{name}"));
    }
    if let Some(p) = post {
        if !p.title.trim().is_empty() {
            add("title", format!("title:{}", p.title));
        }
        for t in &p.tags {
            // A site tag that looks namespaced ("art:x") stays as the site
            // wrote it, without becoming a Hydrus namespace.
            add("post tags", t.replace(':', " "));
        }
    }
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    add("filename", format!("filename:{stem}"));
    if let Some(n) = page_from_name(file_name) {
        add("page", format!("page:{n}"));
    }
    out
}

/// A tag in the namespace the user chose for its kind: `title:x` ->
/// `name:x`, `archive path:x` -> `zip path:x`.
fn renamed(kind: &crate::hydrus::TagKind, tag: &str, ns: &str) -> String {
    let usual = kind.namespace;
    if usual.is_empty() || ns == usual {
        return tag.to_string();
    }
    if let Some(rest) = tag.strip_prefix(usual) {
        if rest.starts_with(':') || rest.starts_with(' ') {
            return format!("{ns}{rest}");
        }
    }
    tag.to_string()
}

/// Which tag services each tag goes to for a client, by its kind's rule:
/// the client's (or the creator's) tag service unless the rule says
/// otherwise. Kinds that aren't objective never go to a tag repository,
/// whatever the rules say, nor to a service not known to be local.
fn route_tags(
    c: &HydrusClient,
    known: &[crate::hydrus::HydrusService],
    default_service: &str,
    tags: &[(&'static str, String)],
) -> std::collections::BTreeMap<String, Vec<String>> {
    let local = |key: &str| {
        key == MY_TAGS
            || known
                .iter()
                .any(|s| s.key == key && s.tag_service && !s.tag_repository)
    };
    let mut out: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for (kind_id, tag) in tags {
        let Some(kind) = crate::hydrus::tag_kind(kind_id) else {
            continue;
        };
        let rule = c.tag_rules.get(*kind_id);
        let tag = match rule.and_then(|r| r.namespace.as_deref()) {
            Some(ns) => renamed(kind, tag, ns),
            None => tag.clone(),
        };
        let Some(tag) = clean_tag(&tag) else { continue };
        let services: Vec<String> = match rule.and_then(|r| r.services.clone()) {
            Some(v) => v,
            None => vec![default_service.to_string()],
        };
        for s in services {
            if !kind.public && !local(&s) {
                continue;
            }
            let list = out.entry(s).or_default();
            if !list.contains(&tag) {
                list.push(tag.clone());
            }
        }
    }
    out
}

/// The tags of the kinds that can be taken back, as last sent.
fn sent_tags(core: &Core, client_id: &str, library_id: i64) -> Option<std::collections::BTreeMap<String, Vec<String>>> {
    let conn = core.db.conn().ok()?;
    conn.query_row(
        "SELECT tags FROM hydrus_sent_tags WHERE client_id = ?1 AND library_id = ?2",
        params![client_id, library_id],
        |r| r.get::<_, String>(0),
    )
    .ok()
    .and_then(|t| serde_json::from_str(&t).ok())
}

fn save_sent_tags(core: &Core, client_id: &str, library_id: i64, tags: &std::collections::BTreeMap<String, Vec<String>>) {
    let Ok(conn) = core.db.conn() else { return };
    let _ = conn.execute(
        "INSERT INTO hydrus_sent_tags (client_id, library_id, tags) VALUES (?1, ?2, ?3)
         ON CONFLICT(client_id, library_id) DO UPDATE SET tags = excluded.tags",
        params![client_id, library_id, serde_json::to_string(tags).unwrap_or_default()],
    );
}

/// Tags sent before and not now, on the services `local` allows (a public
/// tag repository is never edited).
fn taken_back(
    before: &std::collections::BTreeMap<String, Vec<String>>,
    now: &std::collections::BTreeMap<String, Vec<String>>,
    local: impl Fn(&str) -> bool,
) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut out = std::collections::BTreeMap::new();
    for (svc, list) in before {
        if !local(svc) {
            continue;
        }
        let keep = now.get(svc);
        let gone: Vec<String> = list.iter().filter(|t| !keep.is_some_and(|k| k.contains(t))).cloned().collect();
        if !gone.is_empty() {
            out.insert(svc.clone(), gone);
        }
    }
    out
}

/// The post's text as a note, named after its service ("patreon post"),
/// and its embed as `embed description`.
fn notes_for(service: &str, post: Option<&Post>) -> serde_json::Map<String, Value> {
    let mut notes = serde_json::Map::new();
    if let Some(p) = post {
        let text = match p.html.as_deref().filter(|h| !h.trim().is_empty()) {
            Some(h) => crate::passwords::html_to_text(h),
            None => p.text.clone(),
        };
        let text = text.trim();
        if !text.is_empty() {
            notes.insert(format!("{service} post"), Value::String(text.to_string()));
        }
        // An embedded link (a video, a game page…): its title, text and
        // address, as the Kemono & Coomer downloader's `embed description`.
        if let Some(e) = &p.embed {
            let parts: Vec<&str> = [
                e.subject.as_deref(),
                e.description.as_deref(),
                Some(e.url.as_str()),
            ]
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .collect();
            // A bare address says nothing the URLs don't.
            let has_text = [&e.subject, &e.description]
                .iter()
                .any(|x| x.as_deref().is_some_and(|x| !x.trim().is_empty()));
            if has_text {
                notes.insert(
                    "embed description".into(),
                    Value::String(parts.join("\n\n")),
                );
            }
        }
    }
    notes
}

fn creator_name(core: &Core, row: &Row, post: Option<&Post>) -> Option<String> {
    if let Some(n) = post
        .and_then(|p| p.creator_name.clone())
        .filter(|n| !n.trim().is_empty())
    {
        return Some(n);
    }
    let conn = core.db.conn().ok()?;
    conn.query_row(
        "SELECT COALESCE(NULLIF(display_name, ''), name) FROM creators WHERE site = ?1 AND service = ?2 AND id = ?3",
        params![row.site, row.service, row.creator_id],
        |r| r.get::<_, String>(0),
    )
    .ok()
    .or_else(|| {
        conn.query_row(
            "SELECT name FROM subscriptions WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
            params![row.site, row.service, row.creator_id],
            |r| r.get::<_, String>(0),
        )
        .ok()
    })
}

// ---- sending ------------------------------------------------------------------

/// Per-client state kept while the app runs.
#[derive(Default)]
struct Session {
    /// Hydrus refused `stashddl://` URLs: send the others only.
    no_app_links: bool,
    /// This Hydrus can't set modified times (too old for the API call).
    no_times: bool,
    /// This Hydrus (or its API key) can't set file relationships.
    no_relationships: bool,
    /// This Hydrus (or its API key) can't manage pages.
    no_pages: bool,
    /// Pages found or made, by name.
    page_keys: HashMap<String, String>,
    send_progress: SendProgress,
}

/// One pass through the current send queue. A source archive is one item,
/// even if Hydrus imports several of its entries.
#[derive(Default)]
struct SendProgress {
    done: u64,
    total: u64,
}

impl SendProgress {
    fn needs_plan(&self, batch: u64) -> bool {
        self.total - self.done < batch
    }

    fn plan(&mut self, remaining: u64) {
        self.total = self.done + remaining;
    }

    fn settle(&mut self, processed: bool, job: &crate::activity::Running) {
        if self.total == 0 {
            return;
        }
        if processed {
            self.done += 1;
        } else {
            // Deferred files will count next time they're due, not as sent.
            self.total -= 1;
        }
        job.progress(self.done, self.total);
    }
}

/// Show a file just sent in the configs' pages, making ones that are
/// missing (or were closed).
async fn show_in_pages(api: &Api, c: &HydrusClient, session: &mut Session, configs: &[HydrusClient], sha: &str) {
    if session.no_pages {
        return;
    }
    let mut names: Vec<&str> = Vec::new();
    for x in configs.iter().filter(|x| x.page) {
        let n = if x.page_name.trim().is_empty() { crate::hydrus::DEFAULT_PAGE } else { x.page_name.trim() };
        if !names.contains(&n) {
            names.push(n);
        }
    }
    let hashes = [sha.to_string()];
    for name in names {
        let r: Result<()> = async {
            if let Some(key) = session.page_keys.get(name).cloned() {
                match api.add_to_page(&key, &hashes).await {
                    Err(Error::Api { status: 404 | 400, .. }) => {
                        session.page_keys.remove(name);
                    }
                    r => return r,
                }
            }
            if let Some(key) = api.find_page(name).await? {
                api.add_to_page(&key, &hashes).await?;
                session.page_keys.insert(name.to_string(), key);
                return Ok(());
            }
            let key = api.new_page(name, &hashes).await?;
            session.page_keys.insert(name.to_string(), key);
            Ok(())
        }
        .await;
        match r {
            Ok(()) => {}
            Err(Error::Unauthorized(m)) => {
                log::warn!("hydrus {}: can't show files in a page; allow \"manage pages\" for the access key ({m})", c.name);
                session.no_pages = true;
            }
            // Too old for making pages.
            Err(Error::Api { status: 404, message, .. }) => {
                log::warn!("hydrus {}: can't make pages; update Hydrus ({message})", c.name);
                session.no_pages = true;
            }
            Err(e) => log::warn!("hydrus {}: showing a file in page {name}: {e}", c.name),
        }
    }
}

/// Confirm placement before allowing a local copy to be cleaned up. Older
/// clients remain usable with their default domain, but do not silently
/// substitute it when the user requested a particular service.
async fn confirm_domains(api: &Api, sha: &str, domains: &[String]) -> Result<()> {
    api.migrate_files(&[sha.to_owned()], domains).await.map_err(|e| match e {
        Error::Api { status: 404, .. } => Error::other(
            "Hydrus cannot confirm the selected file domains. Update Hydrus or clear the file domain selection to use its default.",
        ),
        e => e,
    })
}

/// Upload a file as a stream (it can be several GB).
async fn upload(api: &Api, path: &str, domains: &[String]) -> Result<crate::hydrus::Imported> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path).await?;
    let stream = futures_util::stream::unfold(file, |mut f| async move {
        let mut buf = vec![0u8; 256 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(buf), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    });
    api.add_file_stream(reqwest::Body::wrap_stream(stream), domains)
        .await
}

/// What a file inside an archive (or an archive itself) gets on top of the
/// post's metadata.
#[derive(Debug, Clone, Default)]
struct Extra {
    /// The file to import, when it isn't the library file itself.
    path: Option<String>,
    /// Its name, for the `filename:` and `page:` tags.
    name: Option<String>,
    /// (kind, tag)
    tags: Vec<(&'static str, String)>,
    notes: Vec<(String, String)>,
}

impl Extra {
    /// The password that opened an archive: a `password` note and the
    /// `password hex:` tag (the bytes as hex, so any password is a valid
    /// tag), as the Kemono & Coomer downloader names them.
    fn with_password(mut self, password: Option<&str>) -> Self {
        if let Some(p) = password.filter(|p| !p.is_empty()) {
            self.notes.push(("password".into(), p.to_string()));
            self.tags.push((
                "password",
                format!("password hex:{}", hex::encode(p.as_bytes())),
            ));
        }
        self
    }
}

/// Import a file: by its path when Hydrus runs on this computer, else by
/// uploading it.
async fn import(
    api: &Api,
    c: &HydrusClient,
    path: &str,
    domains: &[String],
) -> Result<crate::hydrus::Imported> {
    if is_local(&c.url) {
        match api.add_file_path(path, domains).await? {
            // Hydrus couldn't read the path after all: upload it.
            r if r.status == 4 => upload(api, path, domains).await,
            r => Ok(r),
        }
    } else {
        upload(api, path, domains).await
    }
}

/// Send one file and its metadata. Returns the state to record.
#[allow(clippy::too_many_arguments)]
async fn send_one(
    core: &Arc<Core>,
    api: &Api,
    c: &HydrusClient,
    tag_service: &str,
    session: &mut Session,
    row: &Row,
    sha: &str,
    known: Option<&FileState>,
    times: Option<&HashMap<String, i64>>,
    extra: &Extra,
) -> Result<&'static str> {
    let path = extra.path.as_deref().unwrap_or(&row.dest);
    // The creator's own options: their name in Hydrus, their tag service
    // and config in this client, and extra tags.
    let own = creator_tags(core, &row.site, &row.service, &row.creator_id);
    let configs = configs_for(c, &own, &row.site, &row.service);
    let domains = domains_of(&configs);
    let file_name = extra.name.as_deref().unwrap_or(&row.name);
    match known.map(|k| k.state) {
        Some("deleted") | Some("trashed") => return Ok("deleted"),
        Some("present") => {}
        _ => {
            let r = import(api, c, path, &domains).await?;
            match r.status {
                1 | 2 => {}
                3 => return Ok("deleted"),
                7 => {
                    let why = if r.note.is_empty() {
                        "turned down by Hydrus's import options".into()
                    } else {
                        r.note
                    };
                    return Err(Error::Other(format!("vetoed: {why}")));
                }
                _ => {
                    return Err(Error::Other(if r.note.is_empty() {
                        "Hydrus couldn't import the file".into()
                    } else {
                        r.note
                    }))
                }
            }
            if let Some(h) = r.hash.as_deref() {
                if h != sha {
                    log::warn!("hydrus: {file_name} imported as {h}, expected {sha}");
                }
            }
            show_in_pages(api, c, session, &configs, r.hash.as_deref().unwrap_or(sha)).await;
        }
    }
    confirm_domains(api, sha, &domains).await?;
    let site = SiteId::parse(&row.site).ok();
    // A booru post's file (queued for a creator, or from Browse): no post
    // of the site's, so no site post, link or app link; its tags and link
    // are the booru posts'.
    let booru_file = crate::boorus::is_booru_post(&row.post_id);
    let post = match site.filter(|_| !booru_file) {
        Some(s) => core
            .cached_post(s, &row.service, &row.creator_id, &row.post_id)
            .ok()
            .flatten(),
        None => None,
    };
    let name = own
        .hydrus_name
        .clone()
        .or_else(|| creator_name(core, row, post.as_ref()));
    let mut tags = kinded_tags(
        &row.service,
        &row.creator_id,
        name.as_deref(),
        post.as_ref(),
        file_name,
    );
    if booru_file {
        // Its name is the booru post id; a search under "booru" is no creator id.
        tags.retain(|(k, _)| !matches!(*k, "filename" | "page") && !(*k == "creator id" && row.service == "booru"));
    }
    // The booru posts of this file (any booru, by its hashes): their tags
    // and links. Always for a booru post's own file; for other files when
    // Settings → Boorus says so.
    let booru_posts = if booru_file || core.settings().boorus.send_to_hydrus {
        booru_posts_of(core, row.id, sha)
    } else {
        Vec::new()
    };
    if core.db.conn().ok().is_some_and(|conn| crate::boorus::stored_hash_mismatch(&conn, row.id)) {
        tags.push(("booru mismatch", crate::boorus::HASH_MISMATCH_TAG.into()));
    }
    for bp in &booru_posts {
        for t in &bp.tags {
            if !tags.iter().any(|(_, x)| x == t) {
                tags.push(("booru tags", t.clone()));
            }
        }
    }
    tags.extend(extra.tags.iter().cloned());
    tags.extend(own.extra_tags.iter().map(|t| ("extra", t.clone())));
    // The post's own tags as the site gives them: what a file sent before
    // tag rules were tracked has.
    let site_tags: Vec<(&'static str, String)> = tags.iter().filter(|(k, _)| *k == "post tags").cloned().collect();
    // The tag rules' tags; post tags a line replaced aren't sent.
    if let Some(s) = site {
        let auto = core.stored_auto_tags(s, &row.service, &row.creator_id, &row.post_id);
        let gone: HashSet<String> = auto.replaced.iter().filter_map(|t| clean_tag(&t.replace(':', " "))).collect();
        tags.retain(|(k, t)| !(*k == "post tags" && gone.contains(t)));
        tags.extend(auto.for_file(&row.url).into_iter().map(|t| ("tag rules", t)));
    }
    // Versions a file rule paired (twin and pair lines): each file is
    // tagged with its word, and the two are alternates in Hydrus.
    let twins = post.as_ref().map(|p| file_twins(core, p, row)).unwrap_or_default();
    for (word, _) in &twins {
        if let Some(w) = word {
            tags.push(("version", format!("version:{}", w.to_lowercase())));
        }
    }
    // Through each config: its tag service (the creator's own one first)
    // and rules; the default config's tag service is `tag_service`.
    let known_services = core.hydrus.services(&c.id);
    let mut by_service: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    // Those of the kinds that can change under a file (tag rules, post
    // tags), to take back the ones no longer given.
    let changing: Vec<(&'static str, String)> =
        tags.iter().filter(|(k, _)| matches!(*k, "tag rules" | "post tags" | "booru mismatch")).cloned().collect();
    let mut tracked: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    let mut untracked: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for cfg in &configs {
        let cfg_service = if cfg.tag_service == c.tag_service {
            tag_service.to_string()
        } else {
            tag_service_of(core, cfg)
        };
        let default_service = own
            .tag_services
            .get(&c.id)
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or(cfg_service);
        for (svc, list) in route_tags(cfg, &known_services, &default_service, &tags) {
            let into = by_service.entry(svc).or_default();
            for t in list {
                if !into.contains(&t) {
                    into.push(t);
                }
            }
        }
        for (into, from) in [(&mut tracked, &changing), (&mut untracked, &site_tags)] {
            for (svc, list) in route_tags(cfg, &known_services, &default_service, from) {
                let into = into.entry(svc).or_default();
                for t in list {
                    if !into.contains(&t) {
                        into.push(t);
                    }
                }
            }
        }
    }
    let before = sent_tags(core, &c.id, row.id).unwrap_or(untracked);
    api.add_tags(sha, &by_service).await?;
    let gone = taken_back(&before, &tracked, |key| {
        key == MY_TAGS || known_services.iter().any(|s| s.key == key && s.tag_service && !s.tag_repository)
    });
    if !gone.is_empty() {
        api.remove_tags(sha, &gone).await?;
    }
    save_sent_tags(core, &c.id, row.id, &tracked);
    if !session.no_relationships {
        for (_, other) in &twins {
            let Some(other_sha) = other else { continue };
            if other_sha.eq_ignore_ascii_case(sha) {
                continue;
            }
            // Fails while the other one isn't in Hydrus yet; set when it is.
            match api.set_alternates(sha, other_sha).await {
                Ok(()) => {}
                Err(Error::Api { status: 403 | 401, message, .. }) => {
                    log::info!("hydrus {}: can't set file relationships ({message})", c.name);
                    session.no_relationships = true;
                }
                Err(e) => log::debug!("hydrus {}: alternates for {file_name}: {e}", c.name),
            }
        }
    }

    let mut urls: Vec<String> = Vec::new();
    if !booru_file {
        if let Some(s) = site {
            urls.push(core.post_url(s, &row.service, &row.creator_id, &row.post_id));
        }
        if let Some(u) = original_post_url(&row.service, &row.creator_id, &row.post_id) {
            urls.push(u);
        }
    }
    for bp in &booru_posts {
        if !urls.contains(&bp.url) {
            urls.push(bp.url.clone());
        }
    }
    if (row.url.starts_with("http://") || row.url.starts_with("https://"))
        && crate::external::detect(&row.url) != Some(crate::external::Host::Filen) {
        urls.push(row.url.clone());
    }
    urls.dedup();
    let app_link =
        site.filter(|_| !booru_file).map(|s| crate::deeplink::post_link(s, &row.service, &row.creator_id, &row.post_id));
    match app_link {
        Some(link) if !session.no_app_links => {
            let mut all = urls.clone();
            all.push(link.clone());
            match api.associate_urls(sha, &all).await {
                Ok(()) => {}
                Err(Error::Api {
                    status: 400,
                    message,
                    ..
                }) => {
                    // Its http stand-in instead, served by StashDDL itself.
                    log::info!("hydrus {}: no stashddl:// links ({message})", c.name);
                    session.no_app_links = true;
                    crate::deeplink::want_http_links(&core.app, &core.db);
                    urls.extend(crate::deeplink::http_link(&link));
                    api.associate_urls(sha, &urls).await?;
                }
                Err(e) => return Err(e),
            }
        }
        Some(link) => {
            urls.extend(crate::deeplink::http_link(&link));
            api.associate_urls(sha, &urls).await?
        }
        None => api.associate_urls(sha, &urls).await?,
    }
    let mut notes = notes_for(&row.service, post.as_ref());
    for (k, v) in &extra.notes {
        notes.insert(k.clone(), Value::String(v.clone()));
    }
    api.set_notes(sha, &notes).await?;
    if !session.no_times {
        let empty = HashMap::new();
        let have = times.unwrap_or(&empty);
        for (domain, t) in dates_for(core, row, sha, post.as_ref()) {
            // Never move a date forward.
            if have.get(&domain).is_some_and(|h| *h <= t) {
                continue;
            }
            match api.set_modified_time(sha, &domain, t).await {
                Ok(()) => {}
                Err(Error::Api {
                    status, message, ..
                }) if status == 404 || status == 400 => {
                    log::info!("hydrus {}: can't set modified times ({message})", c.name);
                    session.no_times = true;
                    break;
                }
                Err(e @ (Error::NetworkPaused | Error::Unreachable(_) | Error::Unauthorized(_))) => return Err(e),
                Err(e) => {
                    log::warn!(
                        "hydrus {}: {}: setting the {domain} time: {e}",
                        c.name,
                        row.name
                    );
                    break;
                }
            }
        }
    }
    Ok("done")
}

/// The booru posts known for a library file (by its MD5 and SHA-256).
fn booru_posts_of(core: &Core, library_id: i64, sha: &str) -> Vec<crate::boorus::BooruPost> {
    let Ok(conn) = core.db.conn() else { return Vec::new() };
    let md5: Option<String> = conn
        .query_row("SELECT md5 FROM library_files WHERE id = ?1", [library_id], |r| r.get(0))
        .ok()
        .flatten();
    crate::boorus::posts_by_hash(&conn, md5.as_deref(), Some(sha))
        .unwrap_or_default()
        .into_iter()
        .filter(|p| !p.via_hydrus)
        .collect()
}

/// A file's booru posts changed (a lookup found one): its tags and links
/// go to Hydrus again with the next round, for the files sent already.
pub fn booru_posts_changed(core: &Core, md5: Option<&str>, sha256: Option<&str>) {
    let Ok(conn) = core.db.conn() else { return };
    let _ = conn.execute(
        "UPDATE hydrus_sync SET meta_version = 0 WHERE state = 'done' AND library_id IN
           (SELECT id FROM library_files WHERE (?1 IS NOT NULL AND md5 = ?1 COLLATE NOCASE)
                                            OR (?2 IS NOT NULL AND sha256 = ?2 COLLATE NOCASE))",
        params![md5, sha256],
    );
}

/// The other versions of a downloaded file a file rule paired it with:
/// this file's word, and the other version's SHA-256 when it's downloaded.
fn file_twins(core: &Arc<Core>, post: &Post, row: &Row) -> Vec<(Option<String>, Option<String>)> {
    let Ok(conn) = core.db.conn() else {
        return vec![];
    };
    let p = core.with_cached_extras(&conn, post.clone());
    let url = row.url.as_str();
    let sha_of = |u: &str| -> Option<String> {
        conn.query_row(
            "SELECT sha256 FROM library_files WHERE site = ?1 AND service = ?2 AND creator_id = ?3
               AND post_id = ?4 AND COALESCE(original_url, url) = ?5 AND sha256 IS NOT NULL LIMIT 1",
            params![row.site, row.service, row.creator_id, row.post_id, u],
            |r| r.get(0),
        )
        .ok()
    };
    core.file_rules_of(&p)
        .pairs
        .into_iter()
        .filter_map(|x| {
            if x.url == url {
                Some((Some(x.word), sha_of(&x.twin)))
            } else if x.twin == url {
                Some((x.twin_word, sha_of(&x.url)))
            } else {
                None
            }
        })
        .collect()
}

/// The web domain a service's own posts are on, as Hydrus's downloaders
/// name it.
fn service_domain(service: &str) -> Option<&'static str> {
    Some(match service {
        "patreon" => "patreon.com",
        "fanbox" => "fanbox.cc",
        "fantia" => "fantia.jp",
        "subscribestar" => "subscribestar.adult",
        "gumroad" => "gumroad.com",
        "boosty" => "boosty.to",
        "afdian" => "afdian.com",
        "dlsite" => "dlsite.com",
        "fansly" => "fansly.com",
        "onlyfans" => "onlyfans.com",
        "candfans" => "candfans.jp",
        "discord" => "discord.com",
        _ => return None,
    })
}

/// A URL's host without "www.".
fn domain_of(url: &str) -> Option<String> {
    let host = url::Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    Some(host.strip_prefix("www.").unwrap_or(&host).to_string())
}

/// The earliest date StashDDL knows for a file on each web domain: the
/// source service's publish date (and its earlier versions'), when each
/// mirror added it, over every post the file is in, and when file hosts
/// say it was uploaded to them.
fn dates_for(
    core: &Core,
    row: &Row,
    sha: &str,
    post: Option<&Post>,
) -> std::collections::BTreeMap<String, i64> {
    const Y2000: i64 = 946_684_800;
    let latest = now() + 86_400;
    let mut out = std::collections::BTreeMap::new();
    let mut add = |domain: Option<String>, t: i64| {
        if let Some(d) = domain {
            if t > Y2000 && t <= latest {
                let e = out.entry(d).or_insert(t);
                *e = (*e).min(t);
            }
        }
    };
    // The same file in other posts (another site, an older post).
    let mut posts: Vec<Post> = post.cloned().into_iter().collect();
    let others: Vec<(String, String, String, String)> = core
        .db
        .conn()
        .ok()
        .and_then(|conn| {
            let mut st = conn
                .prepare_cached(
                    "SELECT DISTINCT site, service, creator_id, post_id FROM library_files
                     WHERE sha256 = ?1 LIMIT 20",
                )
                .ok()?;
            let rows = st
                .query_map([sha], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .ok()?
                .flatten()
                .collect();
            Some(rows)
        })
        .unwrap_or_default();
    for (site, service, creator_id, post_id) in others {
        if (&site, &service, &creator_id, &post_id)
            == (&row.site, &row.service, &row.creator_id, &row.post_id)
        {
            continue;
        }
        if let Ok(s) = SiteId::parse(&site) {
            if let Ok(Some(p)) = core.cached_post(s, &service, &creator_id, &post_id) {
                posts.push(p);
            }
        }
    }
    for p in &posts {
        let source = (!p.id.starts_with(DM_PREFIX))
            .then(|| service_domain(&p.service).map(String::from))
            .flatten();
        let mirror = domain_of(&core.post_url(p.site, &p.service, &p.creator_id, &p.id));
        add(source.clone(), p.published);
        add(mirror.clone(), p.added);
        for r in &p.revisions {
            add(source.clone(), r.edited);
            add(mirror.clone(), r.added);
        }
    }
    // When file hosts say they got the file.
    let uploads: Vec<(String, i64)> = core
        .db
        .conn()
        .ok()
        .and_then(|conn| {
            let mut st = conn
                .prepare_cached(
                    "SELECT url, uploaded FROM library_files
                     WHERE sha256 = ?1 AND uploaded IS NOT NULL LIMIT 20",
                )
                .ok()?;
            let rows = st
                .query_map([sha], |r| Ok((r.get(0)?, r.get(1)?)))
                .ok()?
                .flatten()
                .collect();
            Some(rows)
        })
        .unwrap_or_default();
    for (url, t) in uploads {
        add(domain_of(&url), t);
    }
    out
}

/// The tag service to use: the client's choice, else "my tags", else its
/// first local tag service.
pub(crate) fn tag_service_of(core: &Core, c: &HydrusClient) -> String {
    if !c.tag_service.is_empty() {
        return c.tag_service.clone();
    }
    let services = core.hydrus.services(&c.id);
    services
        .iter()
        .find(|s| s.key == MY_TAGS)
        .or_else(|| services.iter().find(|s| s.kind == 5))
        .map(|s| s.key.clone())
        .unwrap_or_else(|| MY_TAGS.to_string())
}

fn set_activity(core: &Arc<Core>, id: &str, activity: String) {
    if core.hydrus.set_progress(id, |p| p.activity = activity) {
        crate::hydrus::emit_status(core);
    }
}

fn update_counts(core: &Arc<Core>, id: &str) {
    if let Ok((waiting, synced)) = counts(core, id) {
        if core.hydrus.set_progress(id, |p| {
            p.pending = waiting;
            p.synced = synced;
        }) {
            crate::hydrus::emit_status(core);
        }
    }
}

/// One round for a client. `Ok(true)` when there may be more to do now.
async fn round(core: &Arc<Core>, c: &HydrusClient, session: &mut Session) -> Result<bool> {
    let busy = core.hydrus.is_busy(&c.id);
    let targets = Targets::load(core);
    let rows = pending(core, &targets, &c.id, if busy { BATCH_BUSY } else { BATCH })?;
    if rows.is_empty() {
        session.send_progress = SendProgress::default();
        return Ok(false);
    }
    let api = Api::for_core(core, c)?;
    let tag_service = tag_service_of(core, c);

    let job = crate::activity::start("hydrus", "Sending to Hydrus");
    job.detail(format!("{} · Preparing files", c.name));
    let batch = rows.len() as u64;
    if session.send_progress.needs_plan(batch) {
        let core = core.clone();
        let id = c.id.clone();
        let count = tokio::task::spawn_blocking(move || send_plan(&core, &targets, &id)).await;
        match count {
            Ok(Ok(remaining)) => session.send_progress.plan(remaining.max(batch)),
            _ => session.send_progress = SendProgress::default(),
        }
    }
    job.progress(session.send_progress.done, session.send_progress.total);
    let sending = |detail: String| {
        job.detail(format!("{} · {detail}", c.name));
        set_activity(core, &c.id, detail);
    };

    // Files that can be sent, with their hashes; archives on their own.
    let mut ready: Vec<(Row, String)> = Vec::new();
    let mut archives: Vec<Row> = Vec::new();
    for row in rows {
        let p = Path::new(&row.dest);
        // An archive, or one deleted after extracting (`dest` is its folder).
        if p.is_dir() || is_archive(&row.name) || is_archive(&row.dest) {
            archives.push(row);
            continue;
        }
        if !p.is_file() {
            // Not downloaded because Hydrus had it, or cleaned up after
            // importing: still send the metadata.
            let in_hydrus = row
                .sha256
                .as_deref()
                .and_then(|h| known_state(core, &c.id, &h.to_ascii_lowercase()))
                .is_some_and(|s| s.0 == "present");
            if in_hydrus {
                let sha = row.sha256.clone().unwrap_or_default().to_ascii_lowercase();
                ready.push((row, sha));
            } else {
                mark(core, &c.id, row.id, "skipped", Some("not on disk"))?;
                session.send_progress.settle(true, &job);
            }
            continue;
        }
        let sha = match row.sha256.clone().filter(|h| h.len() == 64) {
            Some(h) => h.to_ascii_lowercase(),
            None => {
                let dest = row.dest.clone();
                match tokio::task::spawn_blocking(move || sha256_file(&dest)).await {
                    Ok(Ok(h)) => {
                        core.db.conn()?.execute(
                            "UPDATE library_files SET sha256 = ?2 WHERE id = ?1",
                            params![row.id, h],
                        )?;
                        h
                    }
                    _ => {
                        retry_later(core, &c.id, row.id, "couldn't read the file")?;
                        session.send_progress.settle(false, &job);
                        continue;
                    }
                }
            }
        };
        ready.push((row, sha));
    }
    for row in &archives {
        sending(format!("Sending what's in {}", row.name));
        match send_archive(core, &api, c, &tag_service, session, row).await {
            Ok((state, note)) => {
                mark(core, &c.id, row.id, state, note.as_deref())?;
                session.send_progress.settle(true, &job);
                if state == "done" {
                    drop_media_archive(core, row);
                }
            }
            Err(e @ Error::NetworkPaused) => return Err(e),
            Err(e @ Error::Unreachable(_)) => {
                core.hydrus.lost(&c.id, "Stopped answering");
                return Err(e);
            }
            Err(Error::Unauthorized(m)) => {
                core.hydrus.recheck();
                return Err(Error::Unauthorized(m));
            }
            Err(e) => {
                log::warn!("hydrus {}: {}: {e}", c.name, row.name);
                retry_later(core, &c.id, row.id, &e.to_string())?;
                session.send_progress.settle(false, &job);
            }
        }
    }
    if ready.is_empty() {
        update_counts(core, &c.id);
        return Ok(true);
    }

    job.detail(format!("{} · Checking files", c.name));
    let hashes: Vec<String> = {
        let mut seen = HashSet::new();
        ready
            .iter()
            .map(|(_, h)| h.clone())
            .filter(|h| seen.insert(h.clone()))
            .collect()
    };
    let states = api.file_states(&hashes).await?;
    record_states(core, &c.id, &states)?;
    let known: HashMap<String, FileState> =
        states.into_iter().map(|s| (s.hash.clone(), s)).collect();

    // What Hydrus has as each file's dates, to only ever set older ones.
    let present: Vec<String> = known
        .values()
        .filter(|k| k.state == "present")
        .map(|k| k.hash.clone())
        .collect();
    let times = if session.no_times || present.is_empty() {
        HashMap::new()
    } else {
        api.modified_times(&present).await.unwrap_or_default()
    };
    let mut imported: Vec<String> = Vec::new();
    let mut left = counts(core, &c.id).map(|x| x.0).unwrap_or(0);
    for (row, sha) in &ready {
        job.detail(format!("{} · Sending {}", c.name, row.name));
        set_activity(core, &c.id, format!("Sending {} ({left} left)", row.name));
        left = (left - 1).max(0);
        match send_one(
            core,
            &api,
            c,
            &tag_service,
            session,
            row,
            sha,
            known.get(sha),
            times.get(sha),
            &Extra::default(),
        )
        .await
        {
            Ok(state) => {
                mark(core, &c.id, row.id, state, None)?;
                session.send_progress.settle(true, &job);
                if state == "done" && known.get(sha).map(|k| k.state) != Some("present") {
                    imported.push(sha.clone());
                }
            }
            Err(e @ Error::NetworkPaused) => return Err(e),
            Err(e @ Error::Unreachable(_)) => {
                core.hydrus.lost(&c.id, "Stopped answering");
                return Err(e);
            }
            Err(Error::Unauthorized(m)) => {
                core.hydrus.recheck();
                return Err(Error::Unauthorized(m));
            }
            Err(Error::Other(m)) if m.starts_with("vetoed: ") => {
                mark(core, &c.id, row.id, "skipped", Some(&m))?;
                session.send_progress.settle(true, &job);
            }
            Err(e) => {
                log::warn!("hydrus {}: {}: {e}", c.name, row.name);
                retry_later(core, &c.id, row.id, &e.to_string())?;
                session.send_progress.settle(false, &job);
            }
        }
        if busy {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    job.detail(format!("{} · Finishing up", c.name));
    // What the new imports are stored as, and where.
    if !imported.is_empty() {
        if let Ok(states) = api.file_states(&imported).await {
            record_states(core, &c.id, &states)?;
        }
    }
    learn_folders(core, &api, c, &hashes).await;
    update_counts(core, &c.id);
    Ok(true)
}

// ---- archives -----------------------------------------------------------------

/// What Hydrus takes from an archive: images, videos, audio.
const MEDIA_EXTS: &[&str] = &[
    "jpg", "jpeg", "jpe", "png", "apng", "gif", "webp", "avif", "bmp", "tif", "tiff", "jxl",
    "heic", "heif", "mp4", "m4v", "webm", "mkv", "mov", "avi", "wmv", "flv", "mpg", "mpeg", "ogv",
    "mp3", "ogg", "oga", "opus", "flac", "wav", "m4a",
];
/// Files in archives that count for nothing: readmes, links, OS leftovers.
const NOISE_EXTS: &[&str] = &[
    "txt", "url", "nfo", "html", "htm", "md", "ini", "db", "ds_store",
];

/// Archives being extracted right now (by path), so two clients don't
/// extract the same one at once.
static EXTRACTING: std::sync::LazyLock<std::sync::Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);

/// A file inside an extracted archive.
#[derive(Debug, Clone, PartialEq)]
struct Member {
    /// Relative to the folder, with `/` between parts.
    rel: String,
    sha: String,
}

/// What an archive holds, sorted.
#[derive(Debug, Default, PartialEq)]
struct Contents {
    media: Vec<Member>,
    /// Anything else worth keeping (PSD, PDF, project files…).
    other: Vec<String>,
    nested: Vec<String>,
}

fn sort_members(members: Vec<Member>) -> Contents {
    let mut out = Contents::default();
    for m in members {
        let lower = m.rel.to_lowercase();
        let name = lower.rsplit('/').next().unwrap_or(&lower);
        // macOS resource forks and dot files.
        if lower.starts_with("__macosx/") || lower.contains("/__macosx/") || name.starts_with('.') {
            continue;
        }
        let ext = ext_of(name);
        if MEDIA_EXTS.contains(&ext.as_str()) {
            out.media.push(m);
        } else if is_archive(name) {
            out.nested.push(m.rel);
        } else if !NOISE_EXTS.contains(&ext.as_str()) && name != "thumbs.db" {
            out.other.push(m.rel);
        }
    }
    out
}

/// The extracted files of an archive (library id), hashing the folder
/// first if that wasn't done when it was extracted.
async fn members_of(core: &Arc<Core>, id: i64, folder: Option<&Path>) -> Result<Vec<Member>> {
    let read = |core: &Core| -> Result<Vec<Member>> {
        let conn = core.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT rel_path, sha256 FROM archive_files WHERE archive_id = ?1 ORDER BY rel_path",
        )?;
        let rows = st
            .query_map([id], |r| {
                Ok(Member {
                    rel: r.get(0)?,
                    sha: r.get::<_, String>(1)?.to_ascii_lowercase(),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    };
    let found = read(core)?;
    let Some(folder) = folder.filter(|_| found.is_empty()) else {
        return Ok(found);
    };
    let core2 = core.clone();
    let folder = folder.to_path_buf();
    tokio::task::spawn_blocking(move || crate::archives::index(&core2, id, &folder))
        .await
        .map_err(|e| Error::other(e.to_string()))??;
    read(core)
}

fn read_members(conn: &r2d2_sqlite::rusqlite::Connection, archive_id: i64) -> Vec<Member> {
    conn.prepare_cached("SELECT rel_path, sha256 FROM archive_files WHERE archive_id = ?1")
        .and_then(|mut st| {
            st.query_map([archive_id], |r| {
                Ok(Member {
                    rel: r.get(0)?,
                    sha: r.get::<_, String>(1)?.to_ascii_lowercase(),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()
        })
        .unwrap_or_default()
}

/// A library archive with this SHA-256 that was extracted (its files are
/// known).
fn extracted_twin(core: &Core, sha256: &str) -> Option<i64> {
    let conn = core.db.conn().ok()?;
    extracted_twin_on(&conn, sha256)
}

fn extracted_twin_on(conn: &r2d2_sqlite::rusqlite::Connection, sha256: &str) -> Option<i64> {
    conn.query_row(
            "SELECT l.id FROM library_files l
             WHERE l.sha256 = ?1 COLLATE NOCASE
               AND EXISTS (SELECT 1 FROM archive_files a WHERE a.archive_id = l.id)
             LIMIT 1",
            [sha256],
            |r| r.get(0),
        )
        .ok()
}

/// Whether an archive (by its SHA-256) holds only images and videos, every
/// one of them in each of `clients` (present, or deleted there). Such an
/// archive counts as had: it isn't downloaded again.
pub(crate) fn archive_in_hydrus(core: &Core, sha256: &str, clients: &[String]) -> bool {
    if clients.is_empty() {
        return false;
    }
    extracted_twin(core, sha256).is_some_and(|id| media_archive_in_hydrus(core, id, clients))
}

/// Whether any client set up now has every image and video of this archive.
pub(crate) fn archive_in_any_client_on(
    conn: &r2d2_sqlite::rusqlite::Connection,
    clients: &[HydrusClient],
    sha256: &str,
) -> bool {
    !clients.is_empty() && extracted_twin_on(conn, sha256).is_some_and(|id| {
        clients.iter().any(|c| media_archive_in_hydrus_on(conn, id, std::slice::from_ref(&c.id)))
    })
}

/// What sending a library file ran into, for the post page: a skip
/// reason, the last error, or an archive's note.
pub fn note_for_on(conn: &r2d2_sqlite::rusqlite::Connection, library_id: i64) -> Option<String> {
    conn.prepare_cached(
        "SELECT error FROM hydrus_sync
         WHERE library_id = ?1 AND state IN ('skipped', 'retry', 'done') AND error IS NOT NULL
         ORDER BY updated_at DESC LIMIT 1",
    )
    .ok()?
    .query_row([library_id], |r| r.get(0))
    .ok()
}

/// The same, for an extracted archive by library id.
fn media_archive_in_hydrus(core: &Core, id: i64, clients: &[String]) -> bool {
    if clients.is_empty() {
        return false;
    }
    let Ok(conn) = core.db.conn() else {
        return false;
    };
    media_archive_in_hydrus_on(&conn, id, clients)
}

fn media_archive_in_hydrus_on(conn: &r2d2_sqlite::rusqlite::Connection, id: i64, clients: &[String]) -> bool {
    let contents = sort_members(read_members(conn, id));
    if contents.media.is_empty() || !contents.other.is_empty() || !contents.nested.is_empty() {
        return false;
    }
    let Ok(mut st) = conn.prepare_cached(
        "SELECT 1 FROM hydrus_files WHERE client_id = ?1 AND sha256 = ?2
           AND state IN ('present', 'deleted', 'trashed')",
    ) else {
        return false;
    };
    contents.media.iter().all(|m| {
        clients
            .iter()
            .all(|c| st.exists(params![c, m.sha]).unwrap_or(false))
    })
}

fn archive_password(core: &Core, id: i64) -> Option<String> {
    core.db
        .conn()
        .ok()?
        .query_row(
            "SELECT password FROM archive_passwords WHERE archive_id = ?1",
            [id],
            |r| r.get(0),
        )
        .ok()
}

/// An archive was extracted (again): look at it afresh.
pub fn archive_changed(core: &Core, library_id: i64) {
    if let Ok(conn) = core.db.conn() {
        let _ = conn.execute(
            "DELETE FROM hydrus_sync WHERE library_id = ?1 AND state != 'other'",
            [library_id],
        );
    }
}

/// "3 other files kept (a.psd, b.pdf…)".
fn listing(what: &str, items: &[String]) -> String {
    let mut names: Vec<&str> = items
        .iter()
        .take(3)
        .map(|r| r.rsplit('/').next().unwrap_or(r))
        .collect();
    if items.len() > 3 {
        names.push("…");
    }
    format!("{} {what} ({})", items.len(), names.join(", "))
}

/// Send what an archive holds: extract it if that wasn't done yet, then
/// import its images and videos, each with the post's metadata plus
/// `archive:<name>`, its path inside and the password. Anything else in it
/// stays in the archive, which is kept (or also imported as it is, by the
/// settings). Returns the state to record and a note for the post page.
async fn send_archive(
    core: &Arc<Core>,
    api: &Api,
    c: &HydrusClient,
    tag_service: &str,
    session: &mut Session,
    row: &Row,
) -> Result<(&'static str, Option<String>)> {
    let skipped = |why: String| Ok(("skipped", Some(why)));
    let path = Path::new(&row.dest);
    // The archive whose extracted files are sent: this one, or the same
    // archive elsewhere when this copy wasn't downloaded (Hydrus had
    // everything in it).
    let mut source = row.id;
    let folder = if path.is_dir() {
        Some(path.to_path_buf())
    } else if !path.is_file() {
        match row.sha256.as_deref().and_then(|h| extracted_twin(core, h)) {
            Some(id) => {
                source = id;
                crate::media::extracted_folder_of(core, id)
            }
            None => return skipped("not on disk".into()),
        }
    } else if !crate::extract::is_archive(path) {
        return skipped("an archive type StashDDL can't open".into());
    } else if crate::extract::is_later_volume(path) {
        return skipped("part of a split archive (sent with its first part)".into());
    } else if let Some(f) = crate::media::extracted_folder_of(core, row.id) {
        Some(f)
    } else {
        if !EXTRACTING.lock().unwrap().insert(row.dest.clone()) {
            return Err(Error::other("being extracted"));
        }
        let r = crate::archives::extract_file(core, row.id, None, None).await;
        EXTRACTING.lock().unwrap().remove(&row.dest);
        match r {
            Ok(crate::extract::Outcome::Done { dest, .. }) => Some(PathBuf::from(dest)),
            Ok(crate::extract::Outcome::NeedsPassword { .. }) => {
                return skipped("needs a password: none from the post or the site opened it".into())
            }
            Err(e) => return skipped(format!("couldn't extract it: {e}")),
        }
    };
    let contents = sort_members(members_of(core, source, folder.as_deref()).await?);
    let password = archive_password(core, source);
    let archive_name = if path.is_dir() {
        row.name.clone()
    } else {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| row.name.clone())
    };

    let hashes: Vec<String> = {
        let mut seen = HashSet::new();
        contents
            .media
            .iter()
            .map(|m| m.sha.clone())
            .filter(|h| seen.insert(h.clone()))
            .collect()
    };
    let mut known: HashMap<String, FileState> = HashMap::new();
    let mut times: HashMap<String, HashMap<String, i64>> = HashMap::new();
    for chunk in hashes.chunks(100) {
        let states = api.file_states(chunk).await?;
        record_states(core, &c.id, &states)?;
        let present: Vec<String> = states
            .iter()
            .filter(|k| k.state == "present")
            .map(|k| k.hash.clone())
            .collect();
        if !session.no_times && !present.is_empty() {
            times.extend(api.modified_times(&present).await.unwrap_or_default());
        }
        known.extend(states.into_iter().map(|s| (s.hash.clone(), s)));
    }

    let mut sent = 0usize;
    let mut imported = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    for m in &contents.media {
        let file = folder
            .as_ref()
            .map(|f| f.join(&m.rel))
            .filter(|f| f.is_file());
        // Cleaned up after an earlier import: metadata only.
        if file.is_none() && known.get(&m.sha).map(|k| k.state) != Some("present") {
            continue;
        }
        let name = m.rel.rsplit('/').next().unwrap_or(&m.rel).to_string();
        let mut extra = Extra {
            path: file.map(|f| f.to_string_lossy().into_owned()),
            name: Some(name),
            tags: vec![("archive", format!("archive:{archive_name}"))],
            notes: Vec::new(),
        };
        if m.rel.contains('/') {
            extra
                .tags
                .push(("archive", format!("archive path:{}", m.rel)));
        }
        let extra = extra.with_password(password.as_deref());
        match send_one(
            core,
            api,
            c,
            tag_service,
            session,
            row,
            &m.sha,
            known.get(&m.sha),
            times.get(&m.sha),
            &extra,
        )
        .await
        {
            Ok(state) => {
                if state == "done" {
                    sent += 1;
                    if known.get(&m.sha).map(|k| k.state) != Some("present") {
                        imported.push(m.sha.clone());
                    }
                }
            }
            Err(e @ (Error::NetworkPaused | Error::Unreachable(_) | Error::Unauthorized(_))) => return Err(e),
            Err(e) => {
                log::warn!("hydrus {}: {} in {}: {e}", c.name, m.rel, row.name);
                failed.push(m.rel.clone());
            }
        }
    }
    if !imported.is_empty() {
        if let Ok(states) = api.file_states(&imported).await {
            record_states(core, &c.id, &states)?;
        }
    }
    if !failed.is_empty() {
        return Err(Error::other(format!(
            "{} of its files didn't go in: {}",
            failed.len(),
            failed.join(", ")
        )));
    }

    // The archive itself: imported as it is when it holds more than media
    // and the settings say so.
    let settings = core.settings().hydrus;
    let mut notes: Vec<String> = Vec::new();
    if !contents.media.is_empty() {
        notes.push(format!(
            "{sent} image{} and video{} from it sent",
            if sent == 1 { "" } else { "s" },
            if sent == 1 { "" } else { "s" }
        ));
    }
    if !contents.other.is_empty() {
        if settings.archive_other == "import" && path.is_file() {
            let sha = match row.sha256.clone().filter(|h| h.len() == 64) {
                Some(h) => h.to_ascii_lowercase(),
                None => {
                    let dest = row.dest.clone();
                    tokio::task::spawn_blocking(move || sha256_file(&dest))
                        .await
                        .map_err(|e| Error::other(e.to_string()))??
                }
            };
            let states = api.file_states(std::slice::from_ref(&sha)).await?;
            record_states(core, &c.id, &states)?;
            let extra = Extra::default().with_password(password.as_deref());
            let state = send_one(
                core,
                api,
                c,
                tag_service,
                session,
                row,
                &sha,
                states.first(),
                None,
                &extra,
            )
            .await?;
            if state == "done" && states.first().map(|k| k.state) != Some("present") {
                if let Ok(states) = api.file_states(&[sha]).await {
                    record_states(core, &c.id, &states)?;
                }
            }
            notes.push(format!(
                "imported as it is for its {}",
                listing("other files", &contents.other)
            ));
        } else {
            notes.push(format!(
                "kept for its {}",
                listing("other files", &contents.other)
            ));
        }
    }
    if !contents.nested.is_empty() {
        notes.push(format!(
            "kept: has {}, not opened",
            listing("archives inside", &contents.nested)
        ));
    }
    if contents.media.is_empty() && contents.other.is_empty() && contents.nested.is_empty() {
        notes.push("nothing in it to send".into());
    }
    Ok(("done", Some(notes.join("; "))))
}

/// Once every client an archive of only images and videos goes to has what
/// was inside, delete the archive (Settings); its extracted files stay.
fn drop_media_archive(core: &Core, row: &Row) {
    let settings = core.settings().hydrus;
    if !settings.drop_media_archives || !Path::new(&row.dest).is_file() {
        return;
    }
    let Some(folder) = crate::media::extracted_folder_of(core, row.id) else {
        return;
    };
    let resolver = Targets::load(core);
    let targets = resolver.ids(&row.site, &row.service, &row.creator_id, &row.post_id);
    if targets.is_empty() {
        return;
    }
    let Ok(conn) = core.db.conn() else {
        return;
    };
    let all_done = targets.iter().all(|id| {
        conn.query_row(
            "SELECT 1 FROM hydrus_sync WHERE client_id = ?1 AND library_id = ?2 AND state = 'done'",
            params![id, row.id],
            |_| Ok(()),
        )
        .is_ok()
    });
    if !all_done {
        return;
    }
    drop(conn);
    // Only images and videos, every one in every target client.
    if !media_archive_in_hydrus(core, row.id, targets) {
        return;
    }
    match core.after_extract(row.id, &folder.to_string_lossy(), true) {
        Ok(true) => log::info!(
            "hydrus: deleted {} (its images and videos are in Hydrus)",
            row.name
        ),
        Ok(false) => {}
        Err(e) => log::warn!("hydrus: deleting {}: {e}", row.name),
    }
}

/// What "Find files Hydrus has" found.
#[derive(Debug, Default, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FoundInHydrus {
    /// Files not downloaded yet that were looked up.
    pub checked: usize,
    /// Of those, the ones every client they go to has: now in the library.
    pub found: usize,
    /// Looked up by URL (no hash known).
    pub by_url: usize,
}

/// Look up the files of cached posts that aren't in the library yet, by
/// hash where the site gives one (in batches) and else by URL, and record
/// the ones Hydrus already has (from its own downloaders, or an earlier
/// install) as downloaded, without downloading or hashing anything.
pub async fn find_in_hydrus(core: &Arc<Core>, client_id: &str) -> Result<FoundInHydrus> {
    /// URL lookups are one request each: at most this many per run.
    const MAX_URLS: usize = 2000;
    let c = core
        .settings()
        .hydrus
        .clients
        .into_iter()
        .find(|c| c.id == client_id)
        .ok_or(Error::NotFound)?;
    let api = Api::for_core(core, &c)?;
    let targets = Targets::load(core);
    let mut settings = core.settings();
    settings.download_root = core.download_root().to_string_lossy().into_owned();
    let mut out = FoundInHydrus::default();
    // (post, file index)
    let mut by_hash: Vec<(Arc<Post>, usize, String)> = Vec::new();
    let mut by_url: Vec<(Arc<Post>, usize)> = Vec::new();
    let mut after = (String::new(), String::new(), String::new(), String::new());
    loop {
        let page: Vec<(String, String, String, String, String)> = {
            let conn = core.db.conn()?;
            let mut st = conn.prepare_cached(
                "SELECT site, service, creator_id, id, data FROM posts
                 WHERE (site, service, creator_id, id) > (?1, ?2, ?3, ?4)
                 ORDER BY site, service, creator_id, id LIMIT 500",
            )?;
            let rows = st
                .query_map(params![after.0, after.1, after.2, after.3], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            rows
        };
        let Some(last) = page.last() else { break };
        after = (
            last.0.clone(),
            last.1.clone(),
            last.2.clone(),
            last.3.clone(),
        );
        let conn = core.db.conn()?;
        let mut have = conn.prepare_cached(
            "SELECT 1 FROM library_files WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4 AND url = ?5",
        )?;
        for (site, service, creator_id, id, data) in page {
            if !targets
                .ids(&site, &service, &creator_id, &id)
                .iter()
                .any(|x| x == client_id)
            {
                continue;
            }
            let Ok(post) = serde_json::from_str::<Post>(&data) else {
                continue;
            };
            let post = Arc::new(post);
            for (i, f) in post.files.iter().enumerate() {
                if have
                    .exists(params![site, service, creator_id, id, f.url])
                    .unwrap_or(true)
                {
                    continue;
                }
                match f.sha256.as_deref().filter(|h| h.len() == 64) {
                    Some(h) => by_hash.push((post.clone(), i, h.to_ascii_lowercase())),
                    None if f.url.starts_with("http") && by_url.len() < MAX_URLS
                        && crate::external::detect(&f.url) != Some(crate::external::Host::Filen) => {
                        by_url.push((post.clone(), i))
                    }
                    None => {}
                }
            }
        }
    }
    out.checked = by_hash.len() + by_url.len();
    let total = out.checked;
    let mut done = 0usize;

    // A hit counts when every client the file goes to has it.
    let in_all = |core: &Core, post: &Post, sha: &str| -> bool {
        let ids = targets.ids(
            post.site.as_str(),
            &post.service,
            &post.creator_id,
            &post.id,
        );
        !ids.is_empty()
            && ids
                .iter()
                .all(|id| known_state(core, id, sha).is_some_and(|s| s.0 == "present"))
    };
    for chunk in by_hash.chunks(100) {
        set_activity(
            core,
            client_id,
            format!("Looking for files ({done} of {total})"),
        );
        let hashes: Vec<String> = chunk.iter().map(|x| x.2.clone()).collect();
        let states = api.file_states(&hashes).await?;
        record_states(core, client_id, &states)?;
        for (post, i, sha) in chunk {
            if in_all(core, post, sha) {
                record_found(core, &settings, post, *i, sha)?;
                out.found += 1;
            }
        }
        done += chunk.len();
    }
    for (post, i) in &by_url {
        if done % 25 == 0 {
            set_activity(
                core,
                client_id,
                format!("Looking for files ({done} of {total})"),
            );
        }
        done += 1;
        out.by_url += 1;
        let url = &post.files[*i].url;
        let files = api.url_files(url).await?;
        let hit = files
            .iter()
            .find(|(st, _)| *st == 1 || *st == 2)
            .map(|(_, h)| h.to_ascii_lowercase());
        if let Some(sha) = hit {
            record_states(
                core,
                client_id,
                &[FileState {
                    hash: sha.clone(),
                    state: "present",
                    ext: None,
                }],
            )?;
            if in_all(core, post, &sha) {
                record_found(core, &settings, post, *i, &sha)?;
                out.found += 1;
            }
        }
    }
    set_activity(core, client_id, String::new());
    update_counts(core, client_id);
    if out.found > 0 {
        core.hydrus.push_wake.notify_one();
    }
    log::info!(
        "hydrus {}: looked up {} files ({} by URL), {} already there",
        c.name,
        out.checked,
        out.by_url,
        out.found
    );
    Ok(out)
}

/// A file Hydrus has: into the library where it would have been
/// downloaded to (it plays from Hydrus), and out of the queue.
fn record_found(
    core: &Core,
    settings: &crate::settings::Settings,
    post: &Post,
    idx: usize,
    sha: &str,
) -> Result<()> {
    let f = &post.files[idx];
    let name = post
        .creator_name
        .clone()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| post.creator_id.clone());
    let pp = crate::paths::post_paths(settings, post, &name);
    let dest = pp.post_dir.join(crate::paths::file_name(
        settings,
        post,
        f,
        idx,
        post.files.len(),
    ));
    let conn = core.db.conn()?;
    let (site, service, creator_id, post_id) = (
        post.site.as_str(),
        &post.service,
        &post.creator_id,
        &post.id,
    );
    conn.execute(
        "INSERT OR IGNORE INTO library_files
           (site, service, creator_id, post_id, url, dest, name, sha256, size, completed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            site,
            service,
            creator_id,
            post_id,
            f.url,
            dest.to_string_lossy(),
            f.name,
            sha,
            f.size,
            now()
        ],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO library_posts (site, service, creator_id, post_id, file_count, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![site, service, creator_id, post_id, post.files.len() as i64, now()],
    )?;
    conn.execute(
        "UPDATE downloads SET status = 'done', error = NULL, sha256 = ?6, updated_at = ?7
         WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4 AND url = ?5
           AND status IN ('queued', 'failed', 'paused')",
        params![site, service, creator_id, post_id, f.url, sha, now()],
    )?;
    Ok(())
}

/// Files whose state hasn't been checked for a day are looked up again (a
/// batch at a time), since files get deleted or imported in Hydrus outside
/// StashDDL. A sent file deleted there is left alone from then on; one
/// imported again gets its metadata again.
async fn recheck_states(core: &Arc<Core>, c: &HydrusClient) -> Result<usize> {
    const BATCH: i64 = 200;
    let stale: Vec<String> = {
        let conn = core.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT sha256 FROM hydrus_files WHERE client_id = ?1 AND checked_at < ?2
             ORDER BY checked_at LIMIT ?3",
        )?;
        let rows = st
            .query_map(params![c.id, now() - 86_400, BATCH], |r| r.get(0))?
            .collect::<std::result::Result<Vec<String>, _>>()?;
        rows
    };
    if stale.is_empty() {
        return Ok(0);
    }
    let api = Api::for_core(core, c)?;
    let states = api.file_states(&stale).await?;
    let was_present = present_of(core, &c.id, &stale)?;
    record_states(core, &c.id, &states)?;
    let gone_now: Vec<String> = states
        .iter()
        .filter(|s| s.state != "present" && s.state != "absent" && was_present.contains(&s.hash))
        .map(|s| s.hash.clone())
        .collect();
    let conn = core.db.conn()?;
    for s in &states {
        let gone = s.state != "present";
        conn.execute(
            if gone {
                "UPDATE hydrus_sync SET state = 'deleted', updated_at = ?3
                 WHERE client_id = ?1 AND state = 'done'
                   AND library_id IN (SELECT id FROM library_files WHERE sha256 = ?2)"
            } else {
                "DELETE FROM hydrus_sync WHERE client_id = ?1 AND state = 'deleted'
                   AND library_id IN (SELECT id FROM library_files WHERE sha256 = ?2)
                   AND ?3 > 0"
            },
            params![c.id, s.hash, now()],
        )?;
    }
    drop(conn);
    deleted_in_hydrus(core, c, &gone_now);
    Ok(states.len())
}

/// Which of these files the client had (as last checked).
fn present_of(core: &Core, client_id: &str, hashes: &[String]) -> Result<HashSet<String>> {
    let conn = core.db.conn()?;
    let mut st = conn.prepare_cached(
        "SELECT 1 FROM hydrus_files WHERE client_id = ?1 AND sha256 = ?2 AND state = 'present'",
    )?;
    let mut out = HashSet::new();
    for h in hashes {
        if st.exists(params![client_id, h])? {
            out.insert(h.clone());
        }
    }
    Ok(out)
}

/// Files the user trashed or deleted in Hydrus (that it had before): with
/// the settings on, they're blocked and/or deleted here too.
fn deleted_in_hydrus(core: &Core, c: &HydrusClient, hashes: &[String]) {
    if hashes.is_empty() {
        return;
    }
    let s = core.settings().hydrus;
    if s.block_hydrus_deleted {
        match core.block_hashes(hashes, &format!("hydrus:{}", c.name)) {
            Ok(n) if n > 0 => log::info!("hydrus {}: blocked {n} files deleted there", c.name),
            Ok(_) => {}
            Err(e) => log::warn!("hydrus {}: blocking deleted files: {e}", c.name),
        }
    }
    if s.delete_with_hydrus {
        match core.delete_library_by_hashes(hashes) {
            Ok(r) if r.files > 0 => {
                log::info!("hydrus {}: deleted {} files here that were deleted there", c.name, r.files);
                use tauri::Emitter;
                let _ = core.app.emit("library-changed", ());
            }
            Ok(_) => {}
            Err(e) => log::warn!("hydrus {}: deleting files deleted there: {e}", c.name),
        }
    }
}

/// Deletions both ways, every few minutes while the client is online:
/// files deleted here go to its trash (setting), and files newly in its
/// trash are handled as `deleted_in_hydrus` says. Files deleted from the
/// trash for good are found by the daily re-check.
async fn sync_deletions(core: &Arc<Core>, c: &HydrusClient) -> Result<()> {
    let s = core.settings().hydrus;
    let api = Api::for_core(core, c)?;
    if s.delete_in_hydrus {
        let queued: Vec<String> = {
            let conn = core.db.conn()?;
            let mut st =
                conn.prepare("SELECT sha256 FROM hydrus_to_trash WHERE client_id = ?1 LIMIT 200")?;
            let v = st.query_map([&c.id], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
            v
        };
        if !queued.is_empty() {
            let states = api.file_states(&queued).await?;
            let here: Vec<String> = states
                .iter()
                .filter(|x| x.state == "present")
                .map(|x| x.hash.clone())
                .collect();
            if !here.is_empty() {
                api.delete_files(&here).await?;
                log::info!("hydrus {}: moved {} files deleted here to its trash", c.name, here.len());
                let trashed: Vec<FileState> = here
                    .iter()
                    .map(|h| FileState { hash: h.clone(), state: "trashed", ext: None })
                    .collect();
                record_states(core, &c.id, &trashed)?;
            }
            let conn = core.db.conn()?;
            for h in &queued {
                conn.execute(
                    "DELETE FROM hydrus_to_trash WHERE client_id = ?1 AND sha256 = ?2",
                    params![c.id, h],
                )?;
            }
        }
    }
    if s.delete_with_hydrus || s.block_hydrus_deleted {
        let trash = api.trashed_hashes().await?;
        let newly: Vec<String> = present_of(core, &c.id, &trash)?.into_iter().collect();
        if !newly.is_empty() {
            let states: Vec<FileState> = newly
                .iter()
                .map(|h| FileState { hash: h.clone(), state: "trashed", ext: None })
                .collect();
            record_states(core, &c.id, &states)?;
            let conn = core.db.conn()?;
            for h in &newly {
                conn.execute(
                    "UPDATE hydrus_sync SET state = 'deleted', updated_at = ?3
                     WHERE client_id = ?1 AND state = 'done'
                       AND library_id IN (SELECT id FROM library_files WHERE sha256 = ?2)",
                    params![c.id, h, now()],
                )?;
            }
            drop(conn);
            deleted_in_hydrus(core, c, &newly);
            update_counts(core, &c.id);
        }
    }
    Ok(())
}

/// Ask where files are for storage folders not in the map yet (one file
/// per folder).
async fn learn_folders(core: &Arc<Core>, api: &Api, c: &HydrusClient, hashes: &[String]) {
    let Ok(map) = crate::hydrus_store::folder_map(core, &c.id) else {
        return;
    };
    let mut asked = HashSet::new();
    let mut changed = false;
    for h in hashes {
        let p2 = h.get(..2).unwrap_or("").to_string();
        let p3 = h.get(..3).unwrap_or("").to_string();
        if map.contains_key(&p2) || map.contains_key(&p3) || !asked.insert(p2) {
            continue;
        }
        if crate::hydrus_store::file_in_client(core, &c.id, h).is_some() {
            continue;
        }
        let present = core
            .db
            .conn()
            .ok()
            .and_then(|conn| {
                conn.query_row(
                    "SELECT state FROM hydrus_files WHERE client_id = ?1 AND sha256 = ?2",
                    params![c.id, h],
                    |r| r.get::<_, String>(0),
                )
                .ok()
            })
            .is_some_and(|s| s == "present");
        if !present {
            continue;
        }
        match api.file_path(h).await {
            Ok(Some(path)) => {
                changed |=
                    crate::hydrus_store::learn_from_path(core, &c.id, &path).unwrap_or(false);
            }
            _ => break,
        }
    }
    if changed {
        if let Ok(r) = crate::hydrus_store::refresh(core, c) {
            if core
                .hydrus
                .set_progress(&c.id, |p| (p.folders, p.folders_unreachable) = r)
            {
                crate::hydrus::emit_status(core);
            }
        }
    }
}

/// Keep sending to each client files go to while it is online.
pub fn spawn(core: Arc<Core>) {
    tauri::async_runtime::spawn(async move {
        let mut sessions: HashMap<String, Session> = HashMap::new();
        let mut last_deletions: HashMap<String, std::time::Instant> = HashMap::new();
        let mut sent_since_cleanup = true;
        let mut last_cleanup = std::time::Instant::now();
        // Let the first status check run before anything is sent.
        tokio::time::sleep(Duration::from_secs(5)).await;
        loop {
            let mut more = false;
            let used = Targets::load(&core).used_clients();
            for c in used.iter().filter(|c| c.enabled) {
                if Api::for_core(&core, c).is_ok_and(|api| api.network.is_paused()) { continue; }

                update_counts(&core, &c.id);
                let mut client_more = false;
                if core.hydrus.is_online(&c.id) {
                    let session = sessions.entry(c.id.clone()).or_default();
                    match round(&core, c, session).await {
                        Ok(m) => client_more = m,
                        Err(e) => {
                            session.send_progress = SendProgress::default();
                            log::warn!("hydrus {}: sending paused: {e}", c.name);
                        }
                    }
                }
                if !client_more
                    && core.hydrus.is_online(&c.id)
                    && last_deletions
                        .get(&c.id)
                        .is_none_or(|t: &std::time::Instant| t.elapsed() > Duration::from_secs(180))
                {
                    last_deletions.insert(c.id.clone(), std::time::Instant::now());
                    if let Err(e) = sync_deletions(&core, c).await {
                        log::info!("hydrus {}: syncing deletions: {e}", c.name);
                    }
                }
                if !client_more && core.hydrus.is_online(&c.id) {
                    match recheck_states(&core, c).await {
                        Ok(n) if n > 0 => update_counts(&core, &c.id),
                        Ok(_) => {}
                        Err(e) => log::info!("hydrus {}: re-checking files: {e}", c.name),
                    }
                }
                more |= client_more;
                if !client_more {
                    let waiting = counts(&core, &c.id).map(|x| x.0).unwrap_or(0);
                    let activity = if waiting == 0 {
                        String::new()
                    } else if core.hydrus.is_online(&c.id) {
                        format!("{waiting} files to send")
                    } else {
                        format!("{waiting} files waiting for Hydrus")
                    };
                    set_activity(&core, &c.id, activity);
                }
            }
            // Clients nothing goes to (any more) show no queue.
            for c in core.settings().hydrus.clients {
                if !used.iter().any(|u| u.id == c.id)
                    && core.hydrus.set_progress(&c.id, |p| {
                        p.pending = 0;
                        p.activity.clear();
                    })
                {
                    crate::hydrus::emit_status(&core);
                }
            }
            if more {
                sent_since_cleanup = true;
            } else if core.settings().hydrus.clean_up && !used.is_empty() {
                // Clean up after sending, and hourly for files that were
                // waiting for an offline client.
                if sent_since_cleanup || last_cleanup.elapsed() > Duration::from_secs(3600) {
                    sent_since_cleanup = false;
                    last_cleanup = std::time::Instant::now();
                    if let Err(e) = crate::hydrus_cleanup::run(&core).await {
                        log::warn!("hydrus clean-up: {e}");
                    }
                }
            }
            if more {
                // Give the rest of the app (and Hydrus) room between rounds.
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                _ = core.hydrus.push_wake.notified() => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_progress_spans_batches_and_leaves_retries_out() {
        let job = crate::activity::start("test", "Hydrus progress test");
        let mut progress = SendProgress::default();
        assert!(progress.needs_plan(25));
        progress.plan(30);
        for _ in 0..25 {
            progress.settle(true, &job);
        }
        assert!(!progress.needs_plan(5));
        progress.settle(false, &job);
        for _ in 0..4 {
            progress.settle(true, &job);
        }
        assert_eq!((progress.done, progress.total), (29, 29));
        assert!(progress.needs_plan(1));
        progress.plan(2);
        progress.settle(true, &job);
        assert_eq!((progress.done, progress.total), (30, 31));
    }

    #[test]
    fn configs_follow_site_service_and_creator() {
        use crate::hydrus::HydrusPreset;
        let mut c = HydrusClient {
            id: "h".into(),
            file_domains: vec!["main".into()],
            tag_service: "t-main".into(),
            ..Default::default()
        };
        c.presets = vec![
            HydrusPreset {
                id: "of".into(),
                services: vec!["onlyfans".into()],
                file_domains: vec!["of-files".into()],
                ..Default::default()
            },
            HydrusPreset {
                id: "cum".into(),
                sites: vec!["cumst".into()],
                tag_service: "t-cum".into(),
                ..Default::default()
            },
            HydrusPreset { id: "manual".into(), file_domains: vec!["m".into()], ..Default::default() },
        ];
        let own = CreatorTags::default();
        // Nothing matches: the default config.
        let x = configs_for(&c, &own, "kemono", "patreon");
        assert_eq!(x.len(), 1);
        assert_eq!(domains_of(&x), vec!["main"]);
        // One matches by service.
        let x = configs_for(&c, &own, "coomer", "onlyfans");
        assert_eq!(domains_of(&x), vec!["of-files"]);
        assert_eq!(x[0].tag_service, "t-main");
        // Both match: both domains (the second inherits the default's).
        let x = configs_for(&c, &own, "cumst", "onlyfans");
        assert_eq!(x.len(), 2);
        assert_eq!(domains_of(&x), vec!["of-files", "main"]);
        assert_eq!(x[1].tag_service, "t-cum");
        // A config with no sites or services is only used when picked.
        let mut own = CreatorTags::default();
        own.presets.insert("h".into(), "manual".into());
        assert_eq!(domains_of(&configs_for(&c, &own, "cumst", "onlyfans")), vec!["m"]);
        own.presets.insert("h".into(), "default".into());
        assert_eq!(domains_of(&configs_for(&c, &own, "cumst", "onlyfans")), vec!["main"]);
        // No domains anywhere: Hydrus's default; one config without: "my files" too.
        let plain = HydrusClient { presets: vec![HydrusPreset { id: "a".into(), sites: vec!["kemono".into()], file_domains: vec!["d".into()], ..Default::default() }], ..Default::default() };
        assert!(domains_of(&configs_for(&plain, &CreatorTags::default(), "coomer", "x")).is_empty());
        let both = HydrusClient { presets: vec![plain.presets[0].clone(), HydrusPreset { id: "b".into(), services: vec!["x".into()], ..Default::default() }], ..Default::default() };
        assert_eq!(domains_of(&configs_for(&both, &CreatorTags::default(), "kemono", "x")), vec!["d", MY_FILES]);
    }

    #[test]
    fn pages_only_from_names() {
        assert_eq!(page_from_name("033.jpg"), Some(33));
        assert_eq!(page_from_name("page 33.png"), Some(33));
        assert_eq!(page_from_name("Comic_Pg_05.jpg"), Some(5));
        assert_eq!(page_from_name("ch2 - page12 final.png"), Some(12));
        assert_eq!(page_from_name("IMG_20240501.jpg"), None);
        assert_eq!(page_from_name("homepage.png"), None);
        assert_eq!(page_from_name("0.jpg"), None);
        assert_eq!(page_from_name("12345.jpg"), None);
        assert_eq!(page_from_name("artwork.png"), None);
    }

    #[test]
    fn renamed_rule_tags_are_taken_back_on_local_services_only() {
        let m = |v: &[(&str, &[&str])]| -> std::collections::BTreeMap<String, Vec<String>> {
            v.iter().map(|(k, t)| (k.to_string(), t.iter().map(|x| x.to_string()).collect())).collect()
        };
        let before = m(&[("local", &["character:nami", "cms"]), ("ptr", &["cms"])]);
        let now = m(&[("local", &["character:nami robin"]), ("ptr", &[])]);
        let gone = taken_back(&before, &now, |k| k == "local");
        assert_eq!(gone, m(&[("local", &["character:nami", "cms"])]));
    }

    #[test]
    fn tags_follow_the_rules() {
        use crate::hydrus::{HydrusService, TagRule};
        let svc = |key: &str, repo: bool| HydrusService {
            key: key.into(),
            name: key.into(),
            kind: if repo { 0 } else { 5 },
            kind_name: String::new(),
            tag_service: true,
            tag_repository: repo,
            file_domain: false,
        };
        let known = vec![svc(MY_TAGS, false), svc("ptr", true), svc("mine2", false)];
        let mut c = HydrusClient::default();
        c.tag_rules.insert(
            "title".into(),
            TagRule {
                services: Some(vec![MY_TAGS.into(), "ptr".into()]),
                namespace: Some("name".into()),
            },
        );
        c.tag_rules.insert(
            "filename".into(),
            TagRule {
                // Not objective: never to the PTR, whatever the rule says.
                services: Some(vec!["ptr".into(), "mine2".into()]),
                namespace: None,
            },
        );
        c.tag_rules.insert(
            "page".into(),
            TagRule {
                services: Some(vec![]),
                namespace: None,
            },
        );
        c.tag_rules.insert(
            "archive".into(),
            TagRule {
                services: None,
                namespace: Some("zip".into()),
            },
        );
        let tags = vec![
            ("creator id", "patreon id:1".to_string()),
            ("title", "title:hello".to_string()),
            ("filename", "filename:page 05".to_string()),
            ("page", "page:5".to_string()),
            ("archive", "archive:a.zip".to_string()),
            ("archive", "archive path:sub/b.png".to_string()),
            ("extra", "my tag".to_string()),
        ];
        let r = route_tags(&c, &known, MY_TAGS, &tags);
        assert_eq!(
            r[MY_TAGS],
            vec![
                "patreon id:1",
                "name:hello",
                "zip:a.zip",
                "zip path:sub/b.png",
                "my tag"
            ]
        );
        assert_eq!(r["ptr"], vec!["name:hello"]);
        assert_eq!(r["mine2"], vec!["filename:page 05"]);
        let mismatch = [("booru mismatch", crate::boorus::HASH_MISMATCH_TAG.to_string())];
        assert_eq!(route_tags(&c, &known, MY_TAGS, &mismatch)[MY_TAGS], vec![crate::boorus::HASH_MISMATCH_TAG]);
        c.tag_rules.insert(
            "booru mismatch".into(),
            TagRule { services: Some(vec!["ptr".into(), "mine2".into()]), namespace: None },
        );
        let routed = route_tags(&c, &known, MY_TAGS, &mismatch);
        assert!(!routed.contains_key("ptr"));
        assert_eq!(routed["mine2"], vec![crate::boorus::HASH_MISMATCH_TAG]);
        // A service not known to be local gets objective kinds only.
        let r = route_tags(&HydrusClient::default(), &[], "unknown", &tags);
        assert_eq!(r["unknown"], vec!["patreon id:1", "title:hello", "page:5"]);
    }

    #[test]
    fn creators_get_siblings() {
        let tmp = std::env::temp_dir().join(format!("stashddl-sibs-{}", std::process::id()));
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
        let conn = core.db.conn().unwrap();
        conn.execute_batch(
            "INSERT INTO subscriptions (site, service, creator_id, name, created_at) VALUES ('kemono', 'patreon', '42', 'Artist', 0);
             INSERT INTO creators (site, service, id, name, display_name) VALUES ('kemono', 'patreon', '42', 'artist_handle', 'Artist');
             INSERT INTO creators (site, service, id, name) VALUES ('pawchive', 'patreon', '42', 'ArtistArt');
             INSERT INTO creator_links (site, service, creator_id, other_site, other_id, checked_at) VALUES ('kemono', 'patreon', '42', 'pawchive', '42', 0);",
        )
        .unwrap();
        drop(conn);
        let pairs = creator_siblings(&core).unwrap();
        let good = "creator:artist".to_string();
        assert!(
            pairs.contains(&("patreon id:42".into(), good.clone())),
            "{pairs:?}"
        );
        assert!(pairs.contains(&("creator:artist_handle".into(), good.clone())));
        assert!(pairs.contains(&("creator:artistart".into(), good.clone())));
        assert!(!pairs.iter().any(|(b, g)| b == g));
        // Renamed for Hydrus: everything, the site's name too, leads there.
        set_creator_tags(
            &core,
            SiteId::parse("kemono").unwrap(),
            "patreon",
            "42",
            CreatorTags {
                hydrus_name: Some(" The  Artist ".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let pairs = creator_siblings(&core).unwrap();
        assert!(
            pairs.contains(&("creator:artist".into(), "creator:the artist".into())),
            "{pairs:?}"
        );
        assert!(pairs.contains(&("patreon id:42".into(), "creator:the artist".into())));
        assert_eq!(
            siblings_txt(&pairs[..1]),
            format!("{}\n{}\n", pairs[0].0, pairs[0].1)
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn embeds_get_a_note() {
        let post: Post = serde_json::from_value(serde_json::json!({
            "site": "kemono", "service": "patreon", "creatorId": "1", "creatorName": null,
            "id": "1", "title": "t", "text": "Hi", "html": null, "published": 0, "added": 0,
            "files": [], "tags": [], "isDetail": true, "prevId": null, "nextId": null,
            "embed": {"url": "https://youtu.be/x", "subject": "My video", "description": "Watch it", "provider": null}
        }))
        .unwrap();
        let notes = notes_for("patreon", Some(&post));
        assert_eq!(notes["patreon post"], "Hi");
        assert_eq!(
            notes["embed description"],
            "My video\n\nWatch it\n\nhttps://youtu.be/x"
        );
    }

    #[test]
    fn tags_follow_the_hydrus_norms() {
        let post: Post = serde_json::from_value(serde_json::json!({
            "site": "kemono", "service": "patreon", "creatorId": "43543630", "creatorName": null,
            "id": "1", "title": "  My Comic  Part 2 ", "text": "", "html": null, "published": 0, "added": 0,
            "files": [], "tags": ["Comic", "-weird", "art:sketch"], "isDetail": true,
            "prevId": null, "nextId": null
        }))
        .unwrap();
        let tags = tags_for(
            "patreon",
            "43543630",
            Some("Some Artist"),
            Some(&post),
            "Page 05.PNG",
        );
        assert_eq!(
            tags,
            vec![
                "patreon id:43543630",
                "creator:some artist",
                "title:my comic part 2",
                "comic",
                "weird",
                "art sketch",
                "filename:page 05",
                "page:5",
            ]
        );
        // No name, or the name is only the id: no creator tag.
        let tags = tags_for("fanbox", "123", Some("123"), None, "a.jpg");
        assert_eq!(tags, vec!["fanbox id:123", "filename:a"]);
    }

    #[test]
    fn sorts_what_archives_hold() {
        let m = |rel: &str| Member {
            rel: rel.into(),
            sha: rel.into(),
        };
        let c = sort_members(vec![
            m("01.png"),
            m("sub/02.JPG"),
            m("clip.mp4"),
            m("__MACOSX/._01.png"),
            m(".DS_Store"),
            m("readme.txt"),
            m("Thumbs.db"),
            m("art.psd"),
            m("more.7z"),
        ]);
        assert_eq!(c.media, vec![m("01.png"), m("sub/02.JPG"), m("clip.mp4")]);
        assert_eq!(c.other, vec!["art.psd"]);
        assert_eq!(c.nested, vec!["more.7z"]);
        assert_eq!(
            Extra::default().with_password(Some("hunter2")).tags,
            vec![("password", "password hex:68756e74657232".to_string())]
        );
    }

    fn write_zip(path: &Path, files: &[(&str, &str)]) {
        use std::io::Write;
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, body) in files {
            z.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap();
    }

    #[tokio::test]
    async fn sends_what_archives_hold() {
        let tmp = std::env::temp_dir().join(format!("stashddl-hydrus-arch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("dl")).unwrap();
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
        let dl = tmp.join("dl");
        write_zip(
            &dl.join("media.zip"),
            &[
                ("a.png", "A"),
                ("sub/b.jpg", "B"),
                ("__MACOSX/._a.png", "x"),
                ("readme.txt", "hi"),
            ],
        );
        write_zip(&dl.join("mixed.zip"), &[("c.png", "C"), ("art.psd", "PSD")]);
        write_zip(
            &dl.join("nested.zip"),
            &[("d.png", "D"), ("inner.zip", "Z")],
        );
        std::fs::write(dl.join("broken.zip"), "not a zip").unwrap();
        let mut ids = HashMap::new();
        let conn = core.db.conn().unwrap();
        for name in ["media.zip", "mixed.zip", "nested.zip", "broken.zip"] {
            let dest = dl.join(name);
            conn.execute(
                "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, size, completed_at)
                 VALUES ('kemono', 'patreon', '42', '7', ?1, ?2, ?3, ?4, 0)",
                params![
                    format!("https://kemono.su/data/{name}"),
                    dest.to_string_lossy(),
                    name,
                    std::fs::metadata(&dest).unwrap().len() as i64
                ],
            )
            .unwrap();
            ids.insert(name, conn.last_insert_rowid());
        }
        // The password that opened it once (kept whatever its source).
        conn.execute(
            "INSERT INTO archive_passwords (archive_id, password, found_at) VALUES (?1, 'hunter2', 0)",
            [ids["media.zip"]],
        )
        .unwrap();
        drop(conn);
        let fake = fake_hydrus(tmp.join("storage"), vec![], vec![]).await;
        let c = HydrusClient {
            id: "h1".into(),
            name: "Home".into(),
            url: fake.url.clone(),
            access_key: "k".into(),
            ..Default::default()
        };
        let mut s = core.settings();
        s.hydrus.clients = vec![c.clone()];
        s.hydrus.default_client = c.id.clone();
        s.hydrus.always_push = true;
        core.update_settings(s).unwrap();
        let mut session = Session::default();
        while round(&core, &c, &mut session).await.unwrap() {}

        let log = fake.log.lock().clone();
        let calls = |p: &str| {
            log.iter()
                .filter(|(x, _)| x == p)
                .map(|(_, b)| b.clone())
                .collect::<Vec<_>>()
        };
        // The images inside go in; no archive does.
        let adds = calls("/add_files/add_file");
        assert_eq!(adds.len(), 4, "{adds:?}");
        assert!(!adds.iter().any(|a| a.contains(".zip\"")));
        let tags = calls("/add_tags/add_tags");
        let b = tags.iter().find(|t| t.contains("filename:b")).unwrap();
        assert!(b.contains("archive:media.zip") && b.contains("archive path:sub/b.jpg"));
        assert!(b.contains("patreon id:42") && b.contains("password hex:68756e74657232"));
        let notes = calls("/add_notes/set_notes");
        assert!(notes
            .iter()
            .any(|n| n.contains("\"password\"") && n.contains("hunter2")));

        let row = |name: &str| -> (String, Option<String>) {
            core.db
                .conn()
                .unwrap()
                .query_row(
                    "SELECT state, error FROM hydrus_sync WHERE client_id = 'h1' AND library_id = ?1",
                    [ids[name]],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap()
        };
        let (st, note) = row("media.zip");
        assert_eq!(st, "done");
        assert!(note.unwrap().contains("2 images and videos"));
        let (st, note) = row("mixed.zip");
        assert_eq!(st, "done");
        assert!(note
            .unwrap()
            .contains("kept for its 1 other files (art.psd)"));
        let (st, note) = row("nested.zip");
        assert_eq!(st, "done");
        assert!(note.unwrap().contains("archives inside"));
        let (st, note) = row("broken.zip");
        assert_eq!(st, "skipped");
        let note = note.unwrap();
        assert!(note.contains("couldn't extract"), "{note}");
        assert_eq!(
            note_for_on(&core.db.conn().unwrap(), ids["broken.zip"])
                .as_deref()
                .map(|n| n.starts_with("couldn't")),
            Some(true)
        );

        // The archive of only images is gone; its files and the others stay.
        assert!(!dl.join("media.zip").exists());
        assert!(dl.join("media/sub/b.jpg").exists());
        assert!(dl.join("mixed.zip").exists() && dl.join("nested.zip").exists());
        let dest: String = core
            .db
            .conn()
            .unwrap()
            .query_row(
                "SELECT dest FROM library_files WHERE id = ?1",
                [ids["media.zip"]],
                |r| r.get(0),
            )
            .unwrap();
        assert!(Path::new(&dest).is_dir());

        // The same archive in another post counts as had.
        core.db
            .conn()
            .unwrap()
            .execute(
                "UPDATE library_files SET sha256 = ?2 WHERE id = ?1",
                params![ids["media.zip"], "ab".repeat(32)],
            )
            .unwrap();
        assert!(archive_in_any_client_on(&core.db.conn().unwrap(), &core.settings().hydrus.clients, &"ab".repeat(32)));
        assert!(matches!(
            precheck(
                &core,
                "kemono",
                "patreon",
                "42",
                "8",
                Some(&"ab".repeat(32)),
                None,
                None
            )
            .await,
            Some(Error::InHydrus(_))
        ));
        // Mixed archives imported as they are, when asked.
        let mut s = core.settings();
        s.hydrus.archive_other = "import".into();
        core.update_settings(s).unwrap();
        archive_changed(&core, ids["mixed.zip"]);
        while round(&core, &c, &mut session).await.unwrap() {}
        let adds: Vec<String> = fake
            .log
            .lock()
            .iter()
            .filter(|(p, b)| p == "/add_files/add_file" && b.contains("mixed.zip"))
            .map(|(_, b)| b.clone())
            .collect();
        assert_eq!(adds.len(), 1);
        assert!(row("mixed.zip").1.unwrap().contains("imported as it is"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn finds_files_hydrus_has() {
        let tmp = std::env::temp_dir().join(format!("stashddl-hydrus-find-{}", std::process::id()));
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
        let had = "aa".repeat(32);
        let missing = "bb".repeat(32);
        let file = |url: &str, name: &str, sha: Option<&str>| {
            serde_json::json!({"url": url, "name": name, "kind": "image", "thumbUrl": null, "thumbhash": null,
                "sha256": sha, "size": 3, "width": null, "height": null, "durationMs": null})
        };
        let post: Post = serde_json::from_value(serde_json::json!({
            "site": "kemono", "service": "patreon", "creatorId": "42", "creatorName": "Artist",
            "id": "7", "title": "Hello", "text": "", "html": null, "published": 1_600_000_000, "added": 0,
            "files": [
                file("https://kemono.su/data/a.png", "a.png", Some(&had)),
                file("https://kemono.su/data/b.png", "b.png", Some(&missing)),
                file("https://example.org/had", "c.png", None),
            ],
            "tags": [], "isDetail": true, "prevId": null, "nextId": null
        }))
        .unwrap();
        let conn = core.db.conn().unwrap();
        conn.execute(
            "INSERT INTO posts (site, service, creator_id, id, title, published, has_detail, data, fetched_at)
             VALUES ('kemono', 'patreon', '42', '7', 'Hello', 0, 1, ?1, 0)",
            [serde_json::to_string(&post).unwrap()],
        )
        .unwrap();
        // a.png waits in the queue.
        conn.execute(
            "INSERT INTO downloads (site, service, creator_id, creator_name, post_id, url, dest, name, status, created_at, updated_at)
             VALUES ('kemono', 'patreon', '42', 'Artist', '7', 'https://kemono.su/data/a.png', '/x/a.png', 'a.png', 'queued', 0, 0)",
            [],
        )
        .unwrap();
        drop(conn);
        let fake = fake_hydrus(tmp.join("storage"), vec![had.clone()], vec![]).await;
        let c = HydrusClient {
            id: "h1".into(),
            name: "Home".into(),
            url: fake.url.clone(),
            access_key: "k".into(),
            ..Default::default()
        };
        let mut s = core.settings();
        s.hydrus.clients = vec![c.clone()];
        s.hydrus.default_client = c.id.clone();
        s.hydrus.always_push = true;
        core.update_settings(s).unwrap();

        let r = find_in_hydrus(&core, "h1").await.unwrap();
        assert_eq!((r.checked, r.found, r.by_url), (3, 2, 1), "{r:?}");
        let conn = core.db.conn().unwrap();
        let names: Vec<String> = conn
            .prepare("SELECT name FROM library_files ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(names, vec!["a.png", "c.png"]);
        let st: String = conn
            .query_row("SELECT status FROM downloads", [], |r| r.get(0))
            .unwrap();
        assert_eq!(st, "done");
        drop(conn);
        // Nothing left to look up but the file Hydrus doesn't have.
        let r = find_in_hydrus(&core, "h1").await.unwrap();
        assert_eq!((r.checked, r.found), (1, 0));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A pretend Hydrus that keeps files in a storage folder and logs
    /// every call.
    struct Fake {
        log: Arc<parking_lot::Mutex<Vec<(String, String)>>>,
        url: String,
        /// Files it has (remove one to "delete" it in Hydrus).
        have: Arc<parking_lot::Mutex<HashSet<String>>>,
    }

    async fn fake_hydrus(
        storage: std::path::PathBuf,
        had: Vec<String>,
        deleted: Vec<String>,
    ) -> Fake {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let log: Arc<parking_lot::Mutex<Vec<(String, String)>>> = Default::default();
        let have: Arc<parking_lot::Mutex<HashSet<String>>> =
            Arc::new(parking_lot::Mutex::new(had.into_iter().collect()));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let (log2, deleted, have2) = (log.clone(), Arc::new(deleted), have.clone());
        tokio::spawn(async move {
            let have = have2;
            loop {
                let Ok((sock, _)) = l.accept().await else {
                    return;
                };
                let (log, have, deleted, storage) =
                    (log2.clone(), have.clone(), deleted.clone(), storage.clone());
                tokio::spawn(async move {
                    let (rd, mut w) = sock.into_split();
                    let mut rd = BufReader::new(rd);
                    loop {
                        let mut line = String::new();
                        if rd.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let target = line.split_whitespace().nth(1).unwrap_or("").to_string();
                        let mut len = 0usize;
                        loop {
                            let mut h = String::new();
                            rd.read_line(&mut h).await.unwrap();
                            if h.trim().is_empty() {
                                break;
                            }
                            if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:")
                            {
                                len = v.trim().parse().unwrap_or(0);
                            }
                        }
                        let mut body = vec![0u8; len];
                        rd.read_exact(&mut body).await.unwrap();
                        let body = String::from_utf8_lossy(&body).to_string();
                        let path = target.split('?').next().unwrap().to_string();
                        let query =
                            urlencoding::decode(target.split_once('?').map(|x| x.1).unwrap_or(""))
                                .unwrap()
                                .to_string();
                        log.lock().push((path.clone(), body.clone()));
                        let (code, out) = match path.as_str() {
                            "/get_files/file_metadata" => {
                                let json = query
                                    .split("hashes=")
                                    .nth(1)
                                    .unwrap()
                                    .split('&')
                                    .next()
                                    .unwrap()
                                    .to_string();
                                let hashes: Vec<String> = serde_json::from_str(&json).unwrap();
                                let meta: Vec<Value> = hashes
                                    .iter()
                                    .map(|h| {
                                        if have.lock().contains(h) {
                                            serde_json::json!({"hash": h, "file_id": 1, "ext": ".png", "is_local": true, "is_trashed": false, "is_deleted": false,
                                                "time_modified_details": {"patreon.com": 1_500_000_000, "local": 1_800_000_000},
                                                "known_urls": [format!("https://danbooru.donmai.us/posts/{}", u32::from_str_radix(&h[..6], 16).unwrap())]})
                                        } else if deleted.contains(h) {
                                            serde_json::json!({"hash": h, "file_id": 2, "ext": ".png", "is_local": false, "is_trashed": false, "is_deleted": true})
                                        } else {
                                            serde_json::json!({"hash": h, "file_id": null})
                                        }
                                    })
                                    .collect();
                                (200, serde_json::json!({ "metadata": meta }).to_string())
                            }
                            "/add_files/add_file" => {
                                let v: Value = serde_json::from_str(&body).unwrap();
                                let h = sha256_file(v["path"].as_str().unwrap()).unwrap();
                                have.lock().insert(h.clone());
                                (
                                    200,
                                    serde_json::json!({"status": 1, "hash": h, "note": ""})
                                        .to_string(),
                                )
                            }
                            "/add_files/migrate_files" if body.contains("invalid-domain") => {
                                (400, r#"{"error":"unknown file service"}"#.to_string())
                            }
                            "/add_urls/associate_url" if body.contains("stashddl://") => {
                                (400, r#"{"error": "unrecognised url"}"#.to_string())
                            }
                            "/add_urls/get_url_files" => {
                                let st = if query.contains("example.org/had") {
                                    let h = have.lock().iter().next().cloned().unwrap();
                                    serde_json::json!([{"status": 2, "hash": h, "note": ""}])
                                } else if query.contains("example.org/gone") {
                                    serde_json::json!([{"status": 3, "hash": deleted[0], "note": ""}])
                                } else {
                                    serde_json::json!([])
                                };
                                (
                                    200,
                                    serde_json::json!({"url_file_statuses": st}).to_string(),
                                )
                            }
                            "/add_tags/add_tags"
                            | "/add_files/migrate_files"
                            | "/add_urls/associate_url"
                            | "/add_notes/set_notes"
                            | "/edit_times/set_time" => (200, "{}".to_string()),
                            "/get_files/file_path" => {
                                let h = query.split("hash=").nth(1).unwrap().to_string();
                                let dir = storage.join(format!("f{}", &h[..2]));
                                std::fs::create_dir_all(&dir).unwrap();
                                let p = dir.join(format!("{h}.png"));
                                std::fs::write(&p, b"in hydrus").unwrap();
                                (
                                    200,
                                    serde_json::json!({"path": p.to_string_lossy()}).to_string(),
                                )
                            }
                            _ => (404, "{}".to_string()),
                        };
                        let resp = format!(
                            "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{out}",
                            out.len()
                        );
                        if w.write_all(resp.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        Fake { log, url, have }
    }

    /// A tiny BMP of one colour: Hydrus imports it as a real image.
    fn bmp(rgb: [u8; 3]) -> Vec<u8> {
        let (w, h) = (4u32, 4u32);
        let row = (w * 3).div_ceil(4) * 4;
        let size = 54 + row * h;
        let mut b = Vec::new();
        b.extend(b"BM");
        b.extend(size.to_le_bytes());
        b.extend([0u8; 4]);
        b.extend(54u32.to_le_bytes());
        b.extend(40u32.to_le_bytes());
        b.extend(w.to_le_bytes());
        b.extend(h.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(24u16.to_le_bytes());
        b.extend([0u8; 4]);
        b.extend((row * h).to_le_bytes());
        b.extend([0u8; 16]);
        for _ in 0..h {
            for _ in 0..w {
                b.extend([rgb[2], rgb[1], rgb[0]]);
            }
            b.extend(vec![0u8; (row - w * 3) as usize]);
        }
        b
    }

    /// Against a real Hydrus: `HYDRUS_URL=http://127.0.0.1:45869 cargo test
    /// real_hydrus -- --ignored --nocapture`. Hydrus must accept the access
    /// request (its "add from api request" window open). Leaves the test
    /// files in that Hydrus.
    #[tokio::test]
    #[ignore]
    async fn real_hydrus() {
        let Ok(url) = std::env::var("HYDRUS_URL") else {
            return;
        };
        let tmp = std::env::temp_dir().join(format!("stashddl-real-hydrus-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("dl")).unwrap();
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

        // Access, as Settings → Request access does it.
        let mut c = HydrusClient {
            id: "real".into(),
            name: "Real".into(),
            url,
            enabled: true,
            ..Default::default()
        };
        c.access_key = Api::new(&c).unwrap().request_access("StashDDL test").await.unwrap();
        let mut s = core.settings();
        s.hydrus.clients = vec![c.clone()];
        s.hydrus.default_client = c.id.clone();
        s.hydrus.always_push = true;
        core.update_settings(s).unwrap();
        let status = crate::hydrus::test(&core, c.clone()).await.unwrap();
        println!(
            "status: {} {} api {:?} hydrus {:?} missing {:?}",
            status.state, status.message, status.api_version, status.hydrus_version, status.missing_permissions
        );
        for sv in &status.services {
            println!("  service {} {} type {}", sv.key, sv.name, sv.kind);
        }
        assert_eq!(status.state, "online", "{}", status.message);
        assert!(status.missing_permissions.is_empty());
        let api = Api::new(&c).unwrap();

        // Files: one new, one Hydrus has already. Colours differ per run so
        // they're new to that Hydrus.
        let seed = (now() % 200) as u8;
        let mut ids = HashMap::new();
        let conn = core.db.conn().unwrap();
        for (i, name) in ["new.bmp", "had.bmp"].iter().enumerate() {
            let dest = tmp.join("dl").join(name);
            std::fs::write(&dest, bmp([seed, i as u8 * 50, 7])).unwrap();
            conn.execute(
                "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, size, completed_at, uploaded)
                 VALUES ('kemono', 'patreon', '42', '7', ?1, ?2, ?3, 1, 0, ?4)",
                params![
                    format!("https://kemono.su/data/{name}"),
                    dest.to_string_lossy(),
                    name,
                    (i == 0).then_some(1_550_000_000i64)
                ],
            )
            .unwrap();
            ids.insert(*name, conn.last_insert_rowid());
        }
        let post: Post = serde_json::from_value(serde_json::json!({
            "site": "kemono", "service": "patreon", "creatorId": "42", "creatorName": "Artist",
            "id": "7", "title": "Hello", "text": "", "html": "<p>Post <b>text</b></p>",
            "published": 1_600_000_000, "added": 1_700_000_000,
            "files": [], "tags": ["Comic"], "isDetail": true, "prevId": null, "nextId": null
        }))
        .unwrap();
        conn.execute(
            "INSERT INTO posts (site, service, creator_id, id, title, published, has_detail, data, fetched_at)
             VALUES ('kemono', 'patreon', '42', '7', 'Hello', 1600000000, 1, ?1, 0)",
            [serde_json::to_string(&post).unwrap()],
        )
        .unwrap();
        drop(conn);
        let had_path = tmp.join("dl/had.bmp").to_string_lossy().into_owned();
        let had = sha256_file(&had_path).unwrap();
        let new = sha256_file(&tmp.join("dl/new.bmp").to_string_lossy()).unwrap();
        let imported = api.add_file_path(&had_path, &[]).await.unwrap();
        println!("pre-import of had.bmp: {imported:?}");

        // Before a download: Hydrus knows one, not the other.
        let states = api.file_states(&[had.clone(), new.clone()]).await.unwrap();
        println!("states: {states:?}");

        let mut session = Session::default();
        while round(&core, &c, &mut session).await.unwrap() {}
        println!(
            "session: no_app_links {} no_times {}",
            session.no_app_links, session.no_times
        );
        let sync: Vec<(i64, String, Option<String>)> = {
            let conn = core.db.conn().unwrap();
            let mut st = conn
                .prepare("SELECT library_id, state, error FROM hydrus_sync WHERE client_id = 'real'")
                .unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        println!("sync: {sync:?}");
        assert!(sync.iter().all(|(_, st, _)| st == "done"), "{sync:?}");

        // Read it back from Hydrus.
        let meta: Value = reqwest::Client::new()
            .get(format!("{}/get_files/file_metadata", c.url.trim_end_matches('/')))
            .header("Hydrus-Client-API-Access-Key", &c.access_key)
            .query(&[
                ("hashes", serde_json::to_string(&[&new, &had]).unwrap()),
                ("include_notes", "true".into()),
            ])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        for m in meta["metadata"].as_array().unwrap() {
            let which = if m["hash"] == new.as_str() { "new" } else { "had" };
            let tags: Vec<&str> = m["tags"][MY_TAGS]["storage_tags"]["0"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            println!("{which}: tags {tags:?}");
            println!("{which}: urls {}", m["known_urls"]);
            println!("{which}: notes {}", m["notes"]);
            let times: Vec<String> = m["time_modified_details"]
                .as_object()
                .map(|o| o.iter().map(|(d, t)| format!("{d}={t}")).collect())
                .unwrap_or_default();
            println!("{which}: domain times {times:?}");
            for want in ["patreon id:42", "creator:artist", "title:hello", "comic"] {
                assert!(tags.contains(&want), "{which}: {want} missing from {tags:?}");
            }
            let urls = m["known_urls"].to_string();
            assert!(urls.contains("patreon.com/posts/7"), "{which}: {urls}");
            assert!(
                urls.contains("stashddl://") || urls.contains("/open/post/"),
                "{which}: no app link in {urls}"
            );
            assert!(m["notes"].to_string().contains("Post"), "{which}");
            assert!(times.iter().any(|t| t.contains("patreon.com") && t.contains("1600000000")), "{which}: {times:?}");
            if which == "new" {
                assert!(times.iter().any(|t| t.contains("kemono.su") && t.contains("1550000000")), "{which}: {times:?}");
            }
        }

        // The other calls StashDDL makes.
        let path = api.file_path(&new).await.unwrap();
        println!("file_path: {path:?}");
        assert!(path.is_some_and(|p| std::path::Path::new(&p).exists()));
        let roots = api.storage_locations().await.unwrap();
        println!("storage_locations: {roots:?}");
        assert!(roots.is_some_and(|r| !r.is_empty()));
        let by_url = api.url_files("https://www.patreon.com/posts/7").await.unwrap();
        println!("url_files: {by_url:?}");
        assert!(by_url.iter().any(|(_, h)| h == &new) && by_url.iter().any(|(_, h)| h == &had));
        let md5 = {
            use md5::Digest;
            hex::encode(md5::Md5::digest(std::fs::read(tmp.join("dl/new.bmp")).unwrap()))
        };
        let by_md5 = api.file_states_md5(&[md5]).await.unwrap();
        println!("file_states_md5: {by_md5:?}");
        assert!(by_md5.iter().any(|f| f.hash == new && f.state == "present"));
        let thumb = api.thumbnail_request(&new).send().await.unwrap();
        println!("thumbnail: {} {:?}", thumb.status(), thumb.headers().get("content-type"));
        assert!(thumb.status().is_success());
        let my_files = "6c6f63616c2066696c6573".to_string();
        api.migrate_files(std::slice::from_ref(&new), std::slice::from_ref(&my_files)).await.unwrap();
        // An upload (Hydrus elsewhere), into a chosen file domain.
        let up = bmp([seed, 200, 9]);
        let streamed = api
            .add_file_stream(reqwest::Body::from(up), std::slice::from_ref(&my_files))
            .await
            .unwrap();
        println!("add_file_stream: {streamed:?}");
        assert!(matches!(streamed.status, 1 | 2));
        let up_hash = streamed.hash.clone().unwrap();
        // Deleted in Hydrus: StashDDL must not see it as present.
        let r = reqwest::Client::new()
            .post(format!("{}/add_files/delete_files", c.url.trim_end_matches('/')))
            .header("Hydrus-Client-API-Access-Key", &c.access_key)
            .json(&serde_json::json!({ "hashes": [&up_hash] }))
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success());
        let after = api.file_states(std::slice::from_ref(&up_hash)).await.unwrap();
        println!("after delete: {after:?}");
        assert!(matches!(after[0].state, "trashed" | "deleted"), "{after:?}");
        drop(core);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn host_upload_dates_count() {
        let tmp = std::env::temp_dir().join(format!("stashddl-hydrus-up-{}", std::process::id()));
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
        let conn = core.db.conn().unwrap();
        for (post, url, up) in [
            ("7", "https://gofile.io/d/AbC#f1", Some(1_650_000_000i64)),
            ("8", "https://www.mediafire.com/file/k", Some(1_640_000_000)),
            ("9", "https://kemono.su/data/x.png", None),
        ] {
            conn.execute(
                "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, sha256, size, completed_at, uploaded)
                 VALUES ('kemono', 'patreon', '42', ?1, ?2, ?1, 'x.png', 'abc', 1, 0, ?3)",
                params![post, url, up],
            )
            .unwrap();
        }
        drop(conn);
        let row = Row {
            id: 1,
            site: "kemono".into(),
            service: "patreon".into(),
            creator_id: "42".into(),
            post_id: "7".into(),
            url: "https://gofile.io/d/AbC#f1".into(),
            dest: String::new(),
            name: "x.png".into(),
            sha256: Some("abc".into()),
        };
        let dates = dates_for(&core, &row, "abc", None);
        assert_eq!(dates.get("gofile.io"), Some(&1_650_000_000));
        assert_eq!(dates.get("mediafire.com"), Some(&1_640_000_000));
        assert_eq!(dates.get("kemono.su"), None);
        drop(core);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn domain_rejection_does_not_change_following_requests() {
        let fake = fake_hydrus(std::path::PathBuf::new(), Vec::new(), Vec::new()).await;
        let api = Api::new(&HydrusClient { url: fake.url, access_key: "k".into(), ..Default::default() }).unwrap();
        let sha = "a".repeat(64);
        assert!(matches!(
            confirm_domains(&api, &sha, &["invalid-domain".into()]).await,
            Err(Error::Api { status: 400, .. })
        ));
        confirm_domains(&api, &sha, &["valid-domain".into()]).await.unwrap();
        assert!(fake.log.lock().iter().any(|(path, body)| {
            path == "/add_files/migrate_files" && body.contains("valid-domain") && !body.contains("invalid-domain")
        }));
    }

    #[tokio::test]
    async fn sends_files_and_metadata() {
        let tmp = std::env::temp_dir().join(format!("stashddl-hydrus-push-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("dl")).unwrap();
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
        // new.png: not in Hydrus; had.png: Hydrus has it; gone.png: deleted
        // in Hydrus; pack.zip: an archive.
        let mut ids = HashMap::new();
        let conn = core.db.conn().unwrap();
        for (name, body) in [
            ("new.png", "new"),
            ("had.png", "had"),
            ("gone.png", "gone"),
            ("pack.zip", "zip"),
        ] {
            let dest = tmp.join("dl").join(name);
            std::fs::write(&dest, body).unwrap();
            conn.execute(
                "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, size, completed_at)
                 VALUES ('kemono', 'patreon', '42', '7', ?1, ?2, ?3, ?4, 0)",
                params![format!("https://kemono.su/data/{name}"), dest.to_string_lossy(), name, body.len() as i64],
            )
            .unwrap();
            ids.insert(name, conn.last_insert_rowid());
        }
        let post: Post = serde_json::from_value(serde_json::json!({
            "site": "kemono", "service": "patreon", "creatorId": "42", "creatorName": "Artist",
            "id": "7", "title": "Hello", "text": "", "html": "<p>Post <b>text</b></p>", "published": 1_600_000_000, "added": 1_700_000_000,
            "files": [], "tags": ["Comic"], "isDetail": true, "prevId": null, "nextId": null
        }))
        .unwrap();
        conn.execute(
            "INSERT INTO posts (site, service, creator_id, id, title, published, has_detail, data, fetched_at)
             VALUES ('kemono', 'patreon', '42', '7', 'Hello', 0, 1, ?1, 0)",
            [serde_json::to_string(&post).unwrap()],
        )
        .unwrap();
        drop(conn);
        let had = sha256_file(&tmp.join("dl/had.png").to_string_lossy()).unwrap();
        let gone = sha256_file(&tmp.join("dl/gone.png").to_string_lossy()).unwrap();
        let fake = fake_hydrus(tmp.join("storage"), vec![had.clone()], vec![gone.clone()]).await;

        let c = HydrusClient {
            id: "h1".into(),
            name: "Home".into(),
            url: fake.url.clone(),
            access_key: "k".into(),
            file_domains: vec!["d1".into()],
            ..Default::default()
        };
        let mut s = core.settings();
        s.hydrus.clients = vec![c.clone()];
        s.hydrus.default_client = c.id.clone();
        s.hydrus.always_push = true;
        core.update_settings(s).unwrap();
        let mut session = Session::default();
        while round(&core, &c, &mut session).await.unwrap() {}

        let log = fake.log.lock().clone();
        let calls = |p: &str| {
            log.iter()
                .filter(|(x, _)| x == p)
                .map(|(_, b)| b.clone())
                .collect::<Vec<_>>()
        };
        // Only the new file is imported, straight from disk.
        let adds = calls("/add_files/add_file");
        assert_eq!(adds.len(), 1, "{adds:?}");
        assert!(adds[0].contains("new.png"));
        // Into the chosen file domain; the file Hydrus had is added to it.
        assert!(
            adds[0].contains(r#""file_service_keys":["d1"]"#),
            "{adds:?}"
        );
        let moved = calls("/add_files/migrate_files");
        assert!(
            moved.iter().any(|m| m.contains(&had) && m.contains("d1")),
            "{moved:?}"
        );
        // Tags, URLs and notes for the new file and the one Hydrus had.
        let tags = calls("/add_tags/add_tags");
        assert_eq!(tags.len(), 2);
        assert!(
            tags[0].contains("patreon id:42")
                && tags[0].contains("creator:artist")
                && tags[0].contains("title:hello")
        );
        assert!(tags[0].contains(MY_TAGS));
        let urls = calls("/add_urls/associate_url");
        assert!(
            urls.iter().any(|u| u.contains("stashddl://")),
            "app link tried once"
        );
        assert!(urls
            .iter()
            .any(|u| u.contains("https://www.patreon.com/posts/7") && !u.contains("stashddl://")));
        // Its http stand-in instead, from then on.
        let stand_in = format!("127.0.0.1:{}/open/post/", crate::deeplink::HTTP_PORT);
        assert!(urls
            .iter()
            .filter(|u| !u.contains("stashddl://"))
            .all(|u| u.contains(&stand_in)));
        let notes = calls("/add_notes/set_notes");
        assert!(notes[0].contains("patreon post") && notes[0].contains("Post text"));
        // Dates: only ones older than Hydrus has. had.png's patreon.com time
        // is older already; the new file gets it; both get the mirror's.
        let times = calls("/edit_times/set_time");
        let patreon: Vec<_> = times.iter().filter(|b| b.contains("patreon.com")).collect();
        assert_eq!(patreon.len(), 1, "{times:?}");
        assert!(patreon[0].contains("1600000000"));
        let mirror =
            domain_of(&core.post_url(SiteId::parse("kemono").unwrap(), "patreon", "42", "7"))
                .unwrap();
        assert_eq!(
            times
                .iter()
                .filter(|b| b.contains(&mirror) && b.contains("1700000000"))
                .count(),
            2,
            "{times:?}"
        );

        let state = |name: &str| -> String {
            core.db
                .conn()
                .unwrap()
                .query_row(
                    "SELECT state FROM hydrus_sync WHERE client_id = 'h1' AND library_id = ?1",
                    [ids[name]],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(state("new.png"), "done");
        assert_eq!(state("had.png"), "done");
        assert_eq!(state("gone.png"), "deleted");
        assert_eq!(state("pack.zip"), "skipped");
        assert_eq!(counts(&core, "h1").unwrap(), (0, 2));
        // Re-checking: had.png was deleted in Hydrus since; it's left alone
        // from then on.
        fake.have.lock().remove(&had);
        core.db
            .conn()
            .unwrap()
            .execute("UPDATE hydrus_files SET checked_at = 0", [])
            .unwrap();
        assert!(recheck_states(&core, &c).await.unwrap() >= 2);
        assert_eq!(state("had.png"), "deleted");
        assert_eq!(counts(&core, "h1").unwrap(), (0, 1));
        // …and imported again: its metadata goes again.
        fake.have.lock().insert(had.clone());
        core.db
            .conn()
            .unwrap()
            .execute("UPDATE hydrus_files SET checked_at = 0", [])
            .unwrap();
        recheck_states(&core, &c).await.unwrap();
        while round(&core, &c, &mut session).await.unwrap() {}
        assert_eq!(state("had.png"), "done");
        assert_eq!(counts(&core, "h1").unwrap(), (0, 2));
        // The post changes: its sent files go again (tags, notes, dates).
        post_changed(&core, &post);
        assert_eq!(counts(&core, "h1").unwrap().0, 2);
        while round(&core, &c, &mut session).await.unwrap() {}
        assert_eq!(counts(&core, "h1").unwrap(), (0, 2));

        // Before downloading: Hydrus's answer decides.
        let mut s = core.settings();
        s.hydrus.clients = vec![c.clone()];
        s.hydrus.default_client = c.id.clone();
        s.hydrus.always_push = true;
        core.update_settings(s).unwrap();
        core.hydrus.set_online_for_test(&c);
        let check = |sha: &str| {
            let core = core.clone();
            let sha = sha.to_string();
            async move {
                precheck(
                    &core,
                    "kemono",
                    "patreon",
                    "42",
                    "7",
                    Some(&sha),
                    None,
                    None,
                )
                .await
            }
        };
        assert!(matches!(check(&had).await, Some(Error::InHydrus(h)) if h == had));
        assert!(matches!(
            check(&gone).await,
            Some(Error::DeletedInHydrus(..))
        ));
        assert!(
            check(&"ab".repeat(32)).await.is_none(),
            "unknown file: download it"
        );
        // No hash known (another host): asked by URL.
        let by_url = |u: &str| {
            let core = core.clone();
            let u = u.to_string();
            async move { precheck(&core, "kemono", "patreon", "42", "7", None, None, Some(&u)).await }
        };
        assert!(matches!(
            by_url("https://example.org/had.png").await,
            Some(Error::InHydrus(_))
        ));
        assert!(matches!(
            by_url("https://example.org/gone.png").await,
            Some(Error::DeletedInHydrus(..))
        ));
        assert!(by_url("https://example.org/new.png").await.is_none());
        let mut s = core.settings();
        s.hydrus.skip_deleted = false;
        core.update_settings(s).unwrap();
        assert!(
            check(&gone).await.is_none(),
            "deleted files download again when asked"
        );
        // The booru links Hydrus has are kept (the boorus aren't asked).
        let (asked, found) = core.booru_hydrus_pass(200).await.unwrap().unwrap();
        assert!(asked >= 1 && found >= 1);
        let posts = core.file_booru_posts(None, None, Some(had.clone())).unwrap();
        let id = u32::from_str_radix(&had[..6], 16).unwrap().to_string();
        assert!(posts.iter().any(|p| p.id == id && p.via_hydrus));
        assert_eq!(core.booru_hydrus_pass(200).await.unwrap(), Some((0, 0)), "asked once a week");
        // Nothing goes to Hydrus: only "check every client" asks it.
        let mut s = core.settings();
        s.hydrus.always_push = false;
        s.hydrus.default_client = String::new();
        core.update_settings(s).unwrap();
        assert!(check(&had).await.is_none(), "no client receives it");
        let mut s = core.settings();
        s.hydrus.check_all_clients = true;
        core.update_settings(s).unwrap();
        assert!(matches!(check(&had).await, Some(Error::InHydrus(h)) if h == had));
        assert!(check(&"ab".repeat(32)).await.is_none());
        assert!(matches!(by_url("https://example.org/had.png").await, Some(Error::InHydrus(_))));
        let mut s = core.settings();
        s.hydrus.check_all_clients = false;
        s.hydrus.always_push = true;
        s.hydrus.default_client = c.id.clone();
        core.update_settings(s).unwrap();

        // Direct reading: with StashDDL's copy gone, the file is read from
        // Hydrus's storage folder (learnt from Hydrus).
        std::fs::remove_file(tmp.join("dl/had.png")).unwrap();
        let p = crate::hydrus_store::library_file_in_hydrus(&core, ids["had.png"])
            .expect("found in Hydrus storage");
        assert!(p.ends_with(&format!("{had}.png")));
        // The storage folder moves to another drive: found again under a
        // root the user gives.
        let moved = tmp.join("moved");
        std::fs::create_dir_all(&moved).unwrap();
        let fdir = format!("f{}", &had[..2]);
        std::fs::rename(tmp.join("storage").join(&fdir), moved.join(&fdir)).unwrap();
        assert!(crate::hydrus_store::library_file_in_hydrus(&core, ids["had.png"]).is_none());
        let c2 = HydrusClient {
            storage_roots: vec![moved.to_string_lossy().into()],
            ..c.clone()
        };
        let (folders, unreachable) = crate::hydrus_store::refresh(&core, &c2).unwrap();
        assert_eq!(unreachable, 0, "{folders} folders");
        assert!(crate::hydrus_store::library_file_in_hydrus(&core, ids["had.png"]).is_some());
        // Unplugged: still in the map, counted as unreachable.
        std::fs::remove_dir_all(&moved).unwrap();
        assert_eq!(
            crate::hydrus_store::refresh(&core, &c2).unwrap(),
            (folders, 1)
        );

        // Clean-up: only new.png is left on disk that Hydrus has (gone.png
        // was deleted there, pack.zip isn't sent).
        let mut s = core.settings();
        s.download_root = tmp.join("dl").to_string_lossy().into();
        core.update_settings(s).unwrap();
        let plan = crate::hydrus_cleanup::preview(&core).unwrap();
        assert_eq!((plan.files, plan.bytes), (1, 3), "{plan:?}");
        assert!(plan.sample[0].ends_with("new.png"));
        // A file that changed since it was sent stays.
        std::fs::write(tmp.join("dl/new.png"), "changed").unwrap();
        let r = crate::hydrus_cleanup::run(&core).await.unwrap();
        assert_eq!((r.files, r.kept), (0, 1));
        std::fs::write(tmp.join("dl/new.png"), "new").unwrap();
        let r = crate::hydrus_cleanup::run(&core).await.unwrap();
        assert_eq!((r.files, r.bytes, r.kept), (1, 3, 0));
        assert!(!tmp.join("dl/new.png").exists());
        assert!(tmp.join("dl/gone.png").exists() && tmp.join("dl/pack.zip").exists());
        // The library still has it.
        let n: i64 = core
            .db
            .conn()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM library_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 4);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn original_urls() {
        assert_eq!(
            original_post_url("patreon", "1", "99").as_deref(),
            Some("https://www.patreon.com/posts/99")
        );
        assert_eq!(original_post_url("discord", "1", "2"), None);
        assert_eq!(original_post_url("patreon", "1", "dm-abc"), None);
        assert!(is_local("http://127.0.0.1:45869"));
        assert!(is_local("https://localhost:45869"));
        assert!(!is_local("http://192.168.1.5:45869"));
    }

    #[tokio::test]
    async fn picks_decide_where_files_go() {
        let tmp =
            std::env::temp_dir().join(format!("stashddl-hydrus-picks-{}", std::process::id()));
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
        let client = |id: &str| HydrusClient {
            id: id.into(),
            name: id.into(),
            url: "http://127.0.0.1:1".into(),
            enabled: true,
            ..Default::default()
        };
        let mut s = core.settings();
        s.hydrus.clients = vec![client("a"), client("b")];
        s.hydrus.default_client = "a".into();
        core.update_settings(s).unwrap();
        let ids = |site: &str, creator: &str, post: &str| {
            let t = Targets::load(&core);
            let (v, src) = t.resolve(site, "patreon", creator, post);
            (v.to_vec(), src)
        };
        // Sending off and nothing picked: nowhere.
        assert_eq!(ids("kemono", "1", "p1"), (vec![], TargetSource::None));
        let mut s = core.settings();
        s.hydrus.always_push = true;
        s.hydrus
            .site_clients
            .insert("pawchive".into(), vec!["b".into(), "gone".into()]);
        core.update_settings(s).unwrap();
        assert_eq!(
            ids("kemono", "1", "p1"),
            (vec!["a".to_string()], TargetSource::Default)
        );
        assert_eq!(
            ids("pawchive", "1", "p1"),
            (vec!["b".to_string()], TargetSource::Site),
            "unknown ids dropped"
        );
        // A creator's pick wins over the site's; a post's over the creator's.
        set_creator_pick(
            &core,
            SiteId::parse("pawchive").unwrap(),
            "patreon",
            "1",
            Some(vec![]),
        )
        .unwrap();
        assert_eq!(ids("pawchive", "1", "p1"), (vec![], TargetSource::Creator));
        set_post_pick(
            &core,
            SiteId::parse("kemono").unwrap(),
            "patreon",
            "1",
            "p1",
            Some(vec!["a".into(), "b".into()]),
        )
        .unwrap();
        // The post's pick holds on any site.
        assert_eq!(
            ids("pawchive", "1", "p1").0,
            vec!["a".to_string(), "b".to_string()]
        );
        assert_eq!(ids("pawchive", "1", "p2"), (vec![], TargetSource::Creator));
        set_creator_pick(
            &core,
            SiteId::parse("pawchive").unwrap(),
            "patreon",
            "1",
            None,
        )
        .unwrap();
        assert_eq!(ids("pawchive", "1", "p2").1, TargetSource::Site);

        // The queue: client b only gets pawchive files and the picked post.
        let conn = core.db.conn().unwrap();
        for (site, post) in [
            ("kemono", "p1"),
            ("kemono", "p2"),
            ("pawchive", "p3"),
            ("kemono", "p4"),
        ] {
            conn.execute(
                "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, size, completed_at)
                 VALUES (?1, 'patreon', '1', ?2, ?3, '/x', 'f.png', 1, 0)",
                params![site, post, format!("https://x/{site}/{post}")],
            )
            .unwrap();
        }
        drop(conn);
        let t = Targets::load(&core);
        let got: Vec<String> = pending(&core, &t, "b", 10)
            .unwrap()
            .into_iter()
            .map(|r| r.post_id)
            .collect();
        assert_eq!(got, vec!["p1", "p3"]);
        assert_eq!(
            counts(&core, "b").unwrap().0,
            2,
            "the others are passed over"
        );
        let got: Vec<String> = pending(&core, &t, "a", 10)
            .unwrap()
            .into_iter()
            .map(|r| r.post_id)
            .collect();
        assert_eq!(got, vec!["p1", "p2", "p4"]);
        // A new pick: passed-over files are looked at again.
        set_creator_pick(
            &core,
            SiteId::parse("kemono").unwrap(),
            "patreon",
            "1",
            Some(vec!["b".into()]),
        )
        .unwrap();
        let t = Targets::load(&core);
        let got: Vec<String> = pending(&core, &t, "b", 10)
            .unwrap()
            .into_iter()
            .map(|r| r.post_id)
            .collect();
        assert_eq!(got, vec!["p1", "p2", "p3", "p4"]);
        let over = creator_overview(&core).unwrap();
        let kemono = over.iter().find(|c| c.site == "kemono").unwrap();
        assert_eq!(
            (kemono.source, kemono.post_picks),
            (TargetSource::Creator, 1)
        );
        assert_eq!(kemono.counts[0].waiting, 3);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
