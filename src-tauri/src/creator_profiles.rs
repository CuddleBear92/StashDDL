//! Shared creator profiles. Only explicit local mappings and reviewed public
//! data are exported; creator directory names, follows and search history are
//! never added to a contribution.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use r2d2_sqlite::rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{Emitter, State};

use crate::accounts::{self, SharedLinks, SharedLinkSync, MAX_LINK_BYTES, MAX_LINK_EDGES};
use crate::boorus::Booru;
use crate::core::Core;
use crate::error::{Error, Result};

pub(crate) const PROFILE_FORMAT: &str = "argonaut-creator-profiles";
pub(crate) const PROFILE_URL: &str =
    "https://raw.githubusercontent.com/The-Nautilus-Society/Argonaut-Cache/main/creator-links/creator_profiles.json";
pub(crate) const PROFILE_V3_URL: &str =
    "https://raw.githubusercontent.com/The-Nautilus-Society/Argonaut-Cache/main/creator-links/creator_profiles_v3.json";
pub(crate) const PROFILE_V2_URL: &str =
    "https://raw.githubusercontent.com/The-Nautilus-Society/Argonaut-Cache/main/creator-links/creator_profiles_v2.json";
pub(crate) const SITE_REGISTRY_URL: &str =
    "https://raw.githubusercontent.com/The-Nautilus-Society/Argonaut-Cache/main/creator-links/site_ids.json";
const MAX_SITES: usize = 4096;
type Row = [String; 4];
type Account = (String, String);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileDocument {
    format: String,
    version: u32,
    links: Vec<Row>,
    blacklist: Vec<Row>,
    booru_queries: Vec<Row>,
    booru_blacklist: Vec<Row>,
    #[serde(default)]
    display_names: Vec<Row>,
    #[serde(default, skip_deserializing, skip_serializing_if = "Vec::is_empty")]
    social_queries: Vec<Row>,
    #[serde(default, skip_deserializing, skip_serializing_if = "Vec::is_empty")]
    social_blacklist: Vec<Row>,
}

type CompactEdge = (u32, String, u32, String);
type CompactQuery = (u32, String, String, Vec<u32>);
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
enum CompactNameValue { Text(String), Account((u32, String)) }
type CompactName = (u32, String, String, CompactNameValue);

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct CompactProfileDocument {
    format: String,
    version: u32,
    sites: Vec<String>,
    links: Vec<CompactEdge>,
    blacklist: Vec<CompactEdge>,
    queries: Vec<CompactQuery>,
    query_blacklist: Vec<CompactQuery>,
    display_names: Vec<CompactName>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ProfileWire { V1(ProfileDocument), Compact(CompactProfileDocument) }

fn site_registry_valid(sites: &[String]) -> bool {
    sites.len() <= MAX_SITES && sites.iter().collect::<BTreeSet<_>>().len() == sites.len()
        && sites.iter().all(|s| s.strip_prefix("service:").is_some_and(|s| accounts::valid_key(s, "1"))
            || s.strip_prefix("booru:").is_some_and(valid_booru_key)
            // A later registry can add social targets. V2 treats these as
            // reserved, unused IDs; typed social rows belong to the newer feed.
            || s.strip_prefix("social:").is_some_and(valid_booru_key))
}

fn valid_booru_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 32 && key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

pub(crate) fn decode_site_registry(bytes: &[u8]) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Registry { List(Vec<String>), Numbered(BTreeMap<String,String>) }
    let sites = match serde_json::from_slice::<Registry>(bytes)? {
        Registry::List(sites) => sites,
        Registry::Numbered(mut map) => {
            if map.len() > MAX_SITES { return Err(Error::other("Oversized creator site registry")); }
            (1..=map.len()).map(|i| map.remove(&i.to_string())
                .ok_or_else(|| Error::other("Creator site IDs must be contiguous positive numbers"))).collect::<Result<Vec<_>>>()?
        }
    };
    if !site_registry_valid(&sites) { return Err(Error::other("Invalid published creator site registry")); }
    Ok(sites)
}

fn site_key(sites: &[String], id: u32, prefix: &str) -> Result<String> {
    id.checked_sub(1).and_then(|i| sites.get(i as usize)).and_then(|key| key.strip_prefix(prefix))
        .map(str::to_owned).ok_or_else(|| Error::other("Invalid creator profile site ID or target type"))
}

impl CompactProfileDocument {
    fn expand(self) -> Result<(ProfileDocument, Vec<String>)> {
        if self.format != PROFILE_FORMAT || !matches!(self.version, 2 | 3) || !site_registry_valid(&self.sites) {
            return Err(Error::other("Invalid compact creator profile registry"));
        }
        let mut remaining = MAX_LINK_EDGES.checked_sub(self.links.len() + self.blacklist.len() + self.display_names.len())
            .ok_or_else(|| Error::other("Too many creator profile entries"))?;
        let edges = |rows: &[CompactEdge]| -> Result<Vec<Row>> {
            rows.iter().map(|(s,i,t,j)| Ok([site_key(&self.sites,*s,"service:")?,i.clone(),site_key(&self.sites,*t,"service:")?,j.clone()])).collect()
        };
        let mut queries = |rows: &[CompactQuery]| -> Result<(Vec<Row>,Vec<Row>)> {
            let mut out = Vec::new();
            let mut socials = Vec::new();
            for (s,i,q,boards) in rows {
                if boards.is_empty() || boards.windows(2).any(|v| v[0] >= v[1]) { return Err(Error::other("Invalid compact query targets")); }
                remaining = remaining.checked_sub(boards.len()).ok_or_else(|| Error::other("Too many expanded creator profile entries"))?;
                let service = site_key(&self.sites,*s,"service:")?;
                for board in boards {
                    if self.version == 3 {
                        if let Ok(target) = site_key(&self.sites,*board,"social:") {
                            let row = [service.clone(),i.clone(),format!("social:{target}"),q.clone()];
                            if social_row(row.clone()).as_ref() != Some(&row) {
                                return Err(Error::other("Invalid public social identifier"));
                            }
                            socials.push(row);
                            continue;
                        }
                    }
                    let row = [service.clone(),i.clone(),site_key(&self.sites,*board,"booru:")?,q.clone()];
                    // New valid Booru keys may be registered before this client
                    // supports them. Validate their public text, but don't apply
                    // unsupported target mappings during sync.
                    if !accounts::valid_key(&row[0],&row[1]) || !valid_booru_key(&row[2])
                        || normalize(&row[3],512).as_deref() != Some(row[3].as_str()) {
                        return Err(Error::other("Invalid creator profile query"));
                    }
                    out.push(row);
                }
            }
            out.sort(); out.dedup();
            socials.sort(); socials.dedup();
            Ok((out,socials))
        };
        let names = self.display_names.iter().map(|(s,i,mode,value)| {
            let value = match (mode.as_str(),value) {
                ("text",CompactNameValue::Text(v)) => v.clone(),
                ("account",CompactNameValue::Account((site,id))) => format!("{}:{id}",site_key(&self.sites,*site,"service:")?),
                _ => return Err(Error::other("Invalid compact creator display name")),
            };
            let row = [site_key(&self.sites,*s,"service:")?,i.clone(),mode.clone(),value];
            if name_row(row.clone()).as_ref() != Some(&row) { return Err(Error::other("Invalid creator profile display name")); }
            Ok(row)
        }).collect::<Result<Vec<Row>>>()?;
        let (booru_queries,social_queries) = queries(&self.queries)?;
        let (booru_blacklist,social_blacklist) = queries(&self.query_blacklist)?;
        let mut doc = ProfileDocument { format: PROFILE_FORMAT.into(), version: 1,
            links: edges(&self.links)?, blacklist: edges(&self.blacklist)?,
            booru_queries, booru_blacklist, social_queries, social_blacklist, display_names: names };
        for rows in [&mut doc.links, &mut doc.blacklist] {
            for [s,i,t,j] in rows.iter_mut() {
                if !accounts::valid_key(s,i) || !accounts::valid_key(t,j) || (&*s,&*i)==(&*t,&*j) { return Err(Error::other("Invalid compact creator account")); }
                if (&*s,&*i)>(&*t,&*j) { std::mem::swap(s,t); std::mem::swap(i,j); }
            }
            rows.sort(); rows.dedup();
        }
        doc.display_names.sort();
        if doc.display_names.windows(2).any(|n| n[0][..2]==n[1][..2])
            || doc.links.iter().any(|r| doc.blacklist.binary_search(r).is_ok())
            || doc.booru_queries.iter().any(|r| doc.booru_blacklist.binary_search(r).is_ok())
            || doc.social_queries.iter().any(|r| doc.social_blacklist.binary_search(r).is_ok()) {
            return Err(Error::other("Conflicting compact creator profile entries"));
        }
        doc.check_size()?;
        if doc.compact_version(&self.sites,self.version)? != self { return Err(Error::other("Non-canonical compact creator profiles")); }
        Ok((doc,self.sites))
    }
}

impl ProfileDocument {
    fn parse(bytes: &[u8]) -> Result<Self> { Ok(Self::parse_wire(bytes)?.0) }

    fn parse_wire(bytes: &[u8]) -> Result<(Self, Vec<String>, u32)> {
        if bytes.len() > MAX_LINK_BYTES { return Err(Error::other("Creator profile cache is too large")); }
        match serde_json::from_slice::<ProfileWire>(bytes)? {
            ProfileWire::V1(doc) => { doc.check_size()?; Ok((doc, Vec::new(), 1)) }
            ProfileWire::Compact(doc) => { let version=doc.version; let (doc, sites) = doc.expand()?; Ok((doc, sites, version)) }
        }
    }

    fn referenced_sites(&self) -> BTreeSet<String> {
        let mut keys = BTreeSet::new();
        for [s,_,t,_] in self.links.iter().chain(&self.blacklist) { keys.insert(format!("service:{s}")); keys.insert(format!("service:{t}")); }
        for [s,_,b,_] in self.booru_queries.iter().chain(&self.booru_blacklist) { keys.insert(format!("service:{s}")); keys.insert(format!("booru:{b}")); }
        for [s,_,target,_] in self.social_queries.iter().chain(&self.social_blacklist) { keys.insert(format!("service:{s}")); keys.insert(target.clone()); }
        for [s,_,mode,value] in &self.display_names {
            keys.insert(format!("service:{s}"));
            if mode == "account" { if let Some((s,_)) = account_ref(value) { keys.insert(format!("service:{s}")); } }
        }
        keys
    }

    fn compact_version(&self, registry: &[String], version:u32) -> Result<CompactProfileDocument> {
        let mut sites = registry.to_vec();
        let known: BTreeSet<_> = registry.iter().cloned().collect();
        let mut referenced = self.referenced_sites();
        if version==2 { referenced.retain(|key| !key.starts_with("social:")); }
        sites.extend(referenced.difference(&known).cloned());
        if !site_registry_valid(&sites) { return Err(Error::other("Invalid or oversized creator profile site registry")); }
        let ids: BTreeMap<_,_> = sites.iter().enumerate().map(|(i,k)|(k.as_str(),i as u32 + 1)).collect();
        let id = |prefix: &str, value: &str| ids.get(format!("{prefix}{value}").as_str()).copied()
            .ok_or_else(|| Error::other("Creator profile registry entry is missing"));
        let edges = |rows: &[Row]| -> Result<Vec<CompactEdge>> {
            rows.iter().map(|[s,i,t,j]| Ok((id("service:",s)?,i.clone(),id("service:",t)?,j.clone()))).collect()
        };
        let queries = |rows: &[Row],social_rows: &[Row]| -> Result<Vec<CompactQuery>> {
            let mut groups = BTreeMap::<_,BTreeSet<_>>::new();
            for [s,i,b,q] in rows { groups.entry((s,i,q)).or_default().insert(id("booru:",b)?); }
            if version==3 {
                for [s,i,target,q] in social_rows { groups.entry((s,i,q)).or_default().insert(id("",target)?); }
            }
            groups.into_iter().map(|((s,i,q),boards)| Ok((id("service:",s)?,i.clone(),q.clone(),boards.into_iter().collect()))).collect()
        };
        let names = self.display_names.iter().map(|[s,i,mode,value]| {
            let value = if mode == "account" {
                let (service,creator) = account_ref(value).ok_or_else(|| Error::other("Invalid creator display-name account"))?;
                CompactNameValue::Account((id("service:",service)?,creator.to_owned()))
            } else { CompactNameValue::Text(value.clone()) };
            Ok((id("service:",s)?,i.clone(),mode.clone(),value))
        }).collect::<Result<Vec<CompactName>>>()?;
        let links = edges(&self.links)?; let blacklist = edges(&self.blacklist)?;
        let query_blacklist = queries(&self.booru_blacklist,&self.social_blacklist)?;
        let queries = queries(&self.booru_queries,&self.social_queries)?;
        Ok(CompactProfileDocument { format: PROFILE_FORMAT.into(), version, sites, links, blacklist, queries, query_blacklist, display_names: names })
    }

    fn retain_registered(&mut self, registry: &[String]) -> usize {
        let registered: BTreeSet<_> = registry.iter().map(String::as_str).collect();
        let has = |prefix: &str, key: &str| registered.contains(format!("{prefix}{key}").as_str());
        let total = |doc: &Self| doc.links.len()+doc.blacklist.len()+doc.booru_queries.len()+doc.booru_blacklist.len()+doc.display_names.len()+doc.social_queries.len()+doc.social_blacklist.len();
        let before = total(self);
        for rows in [&mut self.links, &mut self.blacklist] {
            rows.retain(|[s,_,t,_]| has("service:",s) && has("service:",t));
        }
        for rows in [&mut self.booru_queries, &mut self.booru_blacklist] {
            rows.retain(|[s,_,b,_]| has("service:",s) && has("booru:",b));
        }
        for rows in [&mut self.social_queries,&mut self.social_blacklist] {
            rows.retain(|[s,_,target,_]| has("service:",s) && has("",target));
        }
        self.display_names.retain(|[s,_,mode,v]| has("service:",s) && (mode != "account"
            || account_ref(v).is_some_and(|(s,_)|has("service:",s))));
        before - total(self)
    }

    fn compact_bytes_version(&self, registry: &[String], version:u32) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(&self.compact_version(registry,version)?)?;
        if bytes.len() > MAX_LINK_BYTES { return Err(Error::other("Creator profile cache is too large")); }
        Ok(bytes)
    }

    fn compact_bytes(&self, registry: &[String]) -> Result<Vec<u8>> {
        // Older local exports without a social mapping stay readable as v2.
        let version=if self.social_queries.is_empty() && self.social_blacklist.is_empty() { 2 } else { 3 };
        self.compact_bytes_version(registry,version)
    }

    // Compare the typed document, not raw JSON bytes (the repository adds a newline).
    fn digest(&self) -> Result<String> {
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(self)?)))
    }

    fn check_size(&self) -> Result<()> {
        if self.format != PROFILE_FORMAT || self.version != 1
            || self.links.len() + self.blacklist.len() + self.booru_queries.len()
                + self.booru_blacklist.len() + self.display_names.len() + self.social_queries.len() + self.social_blacklist.len() > MAX_LINK_EDGES
        {
            return Err(Error::other("Unsupported or oversized creator profile cache"));
        }
        Ok(())
    }

    fn counts(&self) -> ProfileCounts {
        ProfileCounts {
            links: self.links.len(), blacklist: self.blacklist.len(),
            booru_queries: self.booru_queries.len(), booru_blacklist: self.booru_blacklist.len(),
            display_names: self.display_names.len(),
            social_queries: self.social_queries.len(), social_blacklist:self.social_blacklist.len(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileCounts {
    pub(crate) links: usize,
    pub(crate) blacklist: usize,
    pub(crate) booru_queries: usize,
    pub(crate) booru_blacklist: usize,
    pub(crate) display_names: usize,
    #[serde(default)]
    pub(crate) social_queries: usize,
    #[serde(default)]
    pub(crate) social_blacklist: usize,
}

pub(crate) fn profile_counts(bytes: &[u8]) -> Result<ProfileCounts> { Ok(ProfileDocument::parse(bytes)?.counts()) }

const PUBLICATION_SETTING: &str = "shared_profiles_publication";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProfilePublication {
    counts: ProfileCounts,
    bytes: usize,
    checked_at: i64,
    snapshot_hash: String,
    pub(crate) version: u32,
    sites: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileCacheStats {
    local: ProfileCounts,
    published: Option<ProfilePublication>,
    matches_published: bool,
    local_bytes: usize,
    missing_site_ids: Vec<String>,
}

fn normalize(s: &str, max: usize) -> Option<String> {
    if s.chars().any(char::is_control) { return None; }
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = s.to_lowercase();
    (!s.is_empty() && s.len() <= max && !["://", "www.", "api_key=", "apikey=", "access_token=",
        "token=", "password=", "authorization="].iter().any(|v| lower.contains(*v))).then_some(s)
}

fn shared_board(key: &str) -> bool {
    Booru::all().iter().any(|b| b.key() == key && b.def().group.is_none())
}

fn query_row(mut row: Row) -> Option<Row> {
    if !accounts::valid_key(&row[0], &row[1]) || !shared_board(&row[2]) { return None; }
    row[3] = normalize(&row[3], 512)?;
    Some(row)
}

pub(crate) const SOCIAL_TARGETS: [&str;5]=["social:x","social:bluesky","social:instagram","social:deviantart","social:pixiv"];

// Only canonical public identifiers, never arbitrary URLs or inferred names.
// Match profiles.py exactly, including the conservative DNS-style Bluesky shape.
fn social_row(mut row: Row) -> Option<Row> {
    if !accounts::valid_key(&row[0],&row[1]) || !row[3].is_ascii() { return None; }
    row[3].make_ascii_lowercase();
    let value=row[3].as_str();
    let bytes=value.as_bytes();
    let alnum=|b:u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let edge=|| bytes.first().is_some_and(|b|alnum(*b)) && bytes.last().is_some_and(|b|alnum(*b));
    let valid=match row[2].as_str() {
        "social:x" => (1..=15).contains(&bytes.len()) && bytes.iter().all(|b|alnum(*b)||*b==b'_'),
        "social:bluesky" => {
            let labels:Vec<_>=value.split('.').collect();
            bytes.len()<=253 && labels.len()>=2
                && labels.last().is_some_and(|v|v.as_bytes().first().is_some_and(u8::is_ascii_lowercase))
                && labels.iter().all(|v| (1..=63).contains(&v.len()) && v.as_bytes().first().is_some_and(|b|alnum(*b))
                    && v.as_bytes().last().is_some_and(|b|alnum(*b)) && v.bytes().all(|b|alnum(b)||b==b'-'))
        },
        "social:instagram" => (1..=30).contains(&bytes.len()) && !value.starts_with('.') && !value.ends_with('.') && !value.contains("..")
            && bytes.iter().all(|b|alnum(*b)||matches!(*b,b'_'|b'.')),
        "social:deviantart" => (1..=20).contains(&bytes.len()) && edge() && bytes.iter().all(|b|alnum(*b)||*b==b'-'),
        "social:pixiv" => (1..=20).contains(&bytes.len()) && bytes[0]!=b'0' && bytes.iter().all(u8::is_ascii_digit),
        _ => false,
    };
    valid.then_some(row)
}

fn account_ref(s: &str) -> Option<(&str, &str)> {
    let (service, id) = s.split_once(':')?;
    accounts::valid_key(service, id).then_some((service, id))
}

fn name_row(mut row: Row) -> Option<Row> {
    if !accounts::valid_key(&row[0], &row[1]) { return None; }
    match row[2].as_str() {
        "text" => row[3] = normalize(&row[3], 256)?,
        "account" => { account_ref(&row[3])?; }
        _ => return None,
    }
    Some(row)
}

fn checked_rows(rows: Vec<Row>, name: bool) -> Result<BTreeSet<Row>> {
    rows.into_iter().map(|r| {
        (if name { name_row(r) } else { query_row(r) })
            .ok_or_else(|| Error::other("Invalid creator profile field"))
    }).collect()
}

// The platform IDs used by linked accounts are canonical for Kemono-family
// mirrors. A known same-platform Cum.st counterpart may use a vanity ID.
// Only cached positive mirror mappings participate; no network lookup or
// guessed name can transfer a query between accounts.
fn mapping_members(conn: &Connection, service: &str, id: &str) -> Result<Vec<Account>> {
    let base = accounts::self_group(conn,service,id)?;
    let mut members: BTreeSet<Account> = base.iter().cloned().collect();
    for (s,i) in base {
        let mut stmt = conn.prepare_cached(
            "SELECT other_id FROM creator_links WHERE service=?1 AND creator_id=?2 AND other_id IS NOT NULL
             AND ((site='cumst' AND other_site<>'cumst') OR (other_site='cumst' AND site<>'cumst'))
             UNION SELECT creator_id FROM creator_links WHERE service=?1 AND other_id=?2
             AND ((site='cumst' AND other_site<>'cumst') OR (other_site='cumst' AND site<>'cumst'))"
        )?;
        for alias in stmt.query_map(params![s,i],|r|r.get::<_,String>(0))? {
            let alias=alias?;
            let linked=accounts::self_group(conn,&s,&alias)?;
            let mut allowed=true;
            let mut blocked=conn.prepare_cached("SELECT 1 FROM removed_links WHERE
                (service=?1 AND creator_id=?2 AND other_service=?3 AND other_id=?4)
                 OR (service=?3 AND creator_id=?4 AND other_service=?1 AND other_id=?2)")?;
            for a in &members {
                for b in &linked {
                    if blocked.exists(params![a.0,a.1,b.0,b.1])? { allowed=false;break; }
                }
                if !allowed { break; }
            }
            if allowed { members.extend(linked); }
        }
    }
    Ok(members.into_iter().collect())
}

fn rows_for(conn: &Connection, table: &str, members: &[Account]) -> Result<Vec<(String, String)>> {
    // This fixed table-name selection performs indexed lookups for the
    // creator's members, not a full scan of the shared map per creator.
    let sql = format!("SELECT booru,query FROM {table} WHERE service=?1 AND creator_id=?2 ORDER BY booru,query");
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut out=vec![];
    for (s,i) in members {
        for row in stmt.query_map(params![s,i], |r| Ok((r.get(0)?,r.get(1)?)))? { out.push(row?); }
    }
    Ok(out)
}

fn canonical_id(conn:&Connection,service:&str,id:&str) -> Result<String> {
    let mut stmt=conn.prepare_cached("SELECT DISTINCT other_id FROM creator_links
        WHERE service=?1 AND creator_id=?2 AND site='cumst' AND other_site<>'cumst' AND other_id IS NOT NULL")?;
    let ids=stmt.query_map(params![service,id],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    // Ambiguous identities never guess or merge.
    Ok(if ids.len()==1 && mapping_members(conn,service,id)?.iter().any(|(s,i)|s==service && i==&ids[0]) { ids[0].clone() } else { id.to_string() })
}

pub(crate) fn query_blocked(conn: &Connection, service: &str, id: &str, booru: &str, query: &str) -> Result<bool> {
    let mut stmt=conn.prepare_cached("SELECT 1 FROM creator_profile_query_blacklist
        WHERE service=?1 AND creator_id=?2 AND booru=?3 AND query=?4")?;
    for (s,i) in mapping_members(conn,service,id)? {
        if stmt.exists(params![s,i,booru,query])? { return Ok(true); }
    }
    Ok(false)
}

pub(crate) fn ensure_creator_profile_alias(core: &Core, service: &str, id: &str) -> Result<()> {
    // A newly discovered or corrected local counterpart may change
    // inherited mappings. Normal UI polling is read-only unless a change
    // really is needed; recheck under the write lock before applying it.
    let conn=core.db.conn()?;
    let needed=reconcile_account(&conn,service,id,true)?;
    drop(conn);
    if needed {
        let mut conn=core.db.conn()?;
        let tx=conn.write_transaction()?;
        reconcile_account(&tx,service,id,false)?;
        tx.commit()?;
    }
    Ok(())
}

pub(crate) fn remember_block(conn: &Connection, service: &str, id: &str, booru: &str, query: &str) -> Result<()> {
    conn.execute("INSERT OR IGNORE INTO creator_profile_query_blacklist VALUES (?1,?2,?3,?4)", params![service,id,booru,query])?;
    conn.execute("DELETE FROM creator_profile_queries WHERE service=?1 AND creator_id=?2 AND booru=?3 AND query=?4",
        params![service,id,booru,query])?;
    Ok(())
}

pub(crate) fn remember_local_block(conn:&Connection,service:&str,id:&str,booru:&str,query:&str) -> Result<()> {
    remember_block(conn,service,id,booru,query)?;
    let canonical=canonical_id(conn,service,id)?;
    if canonical!=id { remember_block(conn,service,&canonical,booru,query)?; }
    Ok(())
}

fn remember_social_block(conn:&Connection,row:&Row) -> Result<()> {
    let [s,i,target,identifier]=row;
    conn.execute("INSERT OR IGNORE INTO creator_profile_social_blacklist VALUES (?1,?2,?3,?4)",params![s,i,target,identifier])?;
    conn.execute("DELETE FROM creator_profile_social_queries WHERE service=?1 AND creator_id=?2 AND target=?3 AND identifier=?4",params![s,i,target,identifier])?;
    Ok(())
}

fn social_rows_for(conn:&Connection,table:&str,members:&[Account]) -> Result<BTreeSet<Row>> {
    let mut stmt=conn.prepare_cached(&format!("SELECT target,identifier FROM {table} WHERE service=?1 AND creator_id=?2"))?;
    let mut out=BTreeSet::new();
    for (s,i) in members {
        for row in stmt.query_map(params![s,i],|r|Ok([s.clone(),i.clone(),r.get(0)?,r.get(1)?]))? {
            if let Some(row)=social_row(row?) { out.insert(row); }
        }
    }
    Ok(out)
}

fn effective_social_rows(conn:&Connection,service:&str,id:&str) -> Result<Vec<ProfileSocial>> {
    let members=mapping_members(conn,service,id)?;
    let blocked=social_rows_for(conn,"creator_profile_social_blacklist",&members)?;
    let blocked:BTreeSet<_>=blocked.iter().map(|r|(&r[2],&r[3])).collect();
    let mut seen=BTreeSet::new();
    Ok(social_rows_for(conn,"creator_profile_social_queries",&members)?.into_iter()
        .filter(|r| !blocked.contains(&(&r[2],&r[3])) && seen.insert((r[2].clone(),r[3].clone())))
        .map(Into::into).collect())
}

/// Materialize one effective query per board, for the existing galleries,
/// counts, tag links and follows. A local explicit distinct query wins; an
/// exact blocked query never wins, even through another linked account.
fn reconcile_account(conn: &Connection, service: &str, id: &str, dry_run: bool) -> Result<bool> {
    let mut members=mapping_members(conn,service,id)?;
    members.sort_by_key(|(s,i)| (s!=service || i!=id,s.clone(),i.clone()));
    let mut changed=false;
    let blocked: BTreeSet<(String,String)> = rows_for(conn,"creator_profile_query_blacklist",&members)?.into_iter().collect();
    let mut chosen = BTreeMap::<String,String>::new();
    for (board,query) in rows_for(conn,"creator_profile_queries",&members)? {
        if !blocked.contains(&(board.clone(),query.clone())) {
            chosen.entry(board).or_insert(query);
        }
    }
    let mut st = conn.prepare_cached("SELECT booru,search,source FROM booru_creators WHERE service=?1 AND creator_id=?2")?;
    let old = st.query_map(params![service,id], |r| Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,String>(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(st);
    for (board,search,source) in old {
        let forbidden = search.as_ref().is_some_and(|q| blocked.contains(&(board.clone(),q.clone())));
        if source == "user" && !forbidden {
            chosen.remove(&board);
            continue;
        }
        if !forbidden && chosen.get(&board).is_some_and(|q| search.as_ref() == Some(q)) {
            if source!="shared" {
                changed=true;
                if !dry_run { conn.execute("UPDATE booru_creators SET source='shared' WHERE service=?1 AND creator_id=?2 AND booru=?3",
                    params![service,id,board])?; }
            }
            chosen.remove(&board);
            continue;
        }
        if forbidden || source == "shared" || chosen.contains_key(&board) {
            changed=true;
            if !dry_run {
                conn.execute("DELETE FROM booru_creator_posts WHERE service=?1 AND creator_id=?2 AND booru=?3",params![service,id,board])?;
                conn.execute("DELETE FROM booru_creators WHERE service=?1 AND creator_id=?2 AND booru=?3",params![service,id,board])?;
            }
        }
    }
    for (board,query) in chosen {
        changed=true;
        if !dry_run { conn.execute("INSERT INTO booru_creators(service,creator_id,booru,search,source,checked_at)
            VALUES(?1,?2,?3,?4,'shared',?5)",params![service,id,board,query,crate::db::now()])?; }
    }
    Ok(changed)
}

pub(crate) fn reconcile_accounts(conn: &Connection, accounts: &[Account]) -> Result<()> {
    // Keep graph updates and mapping changes in the same write transaction.
    let mut affected = BTreeSet::new();
    for (s,i) in accounts {
        affected.extend(mapping_members(conn,s,i)?);
    }
    for (service,id) in affected {
        reconcile_account(conn,&service,&id,false)?;
    }
    Ok(())
}

pub(crate) fn reconcile_all(conn: &Connection) -> Result<()> {
    let mut st = conn.prepare("SELECT service,creator_id FROM creator_profile_queries
        UNION SELECT service,creator_id FROM creator_profile_query_blacklist
        UNION SELECT service,creator_id FROM booru_creators WHERE source='shared'")?;
    let accounts: Vec<Account> = st.query_map([], |r| Ok((r.get(0)?,r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    drop(st);
    reconcile_accounts(conn,&accounts)
}

impl Core {
    pub(crate) fn import_creator_profiles(&self, bytes: &[u8]) -> Result<SharedLinkSync> {
        self.import_profile_document(ProfileDocument::parse(bytes)?)
    }

    pub(crate) fn profile_publication(&self) -> Result<Option<ProfilePublication>> {
        // Older clients never saved these counts. An invalid/missing record
        // means the next successful download must read the full JSON.
        Ok(self.db.get_setting(PUBLICATION_SETTING)?.and_then(|raw| serde_json::from_str(&raw).ok()))
    }

    pub(crate) fn touch_profile_publication(&self, registry: Option<Vec<String>>) -> Result<()> {
        let mut publication = self.profile_publication()?
            .ok_or_else(|| Error::other("No published creator profile snapshot has been checked"))?;
        if let Some(registry) = registry {
            if publication.version < 2 || !site_registry_valid(&registry) || !registry.starts_with(&publication.sites) {
                return Err(Error::other("Published site IDs changed or registry is stale; sync again later"));
            }
            publication.sites = registry;
        } else if publication.version >= 2 {
            return Err(Error::other("Published creator site registry is unavailable"));
        }
        publication.checked_at = crate::db::now();
        self.save_profile_publication(&publication)
    }

    fn save_profile_publication(&self, publication: &ProfilePublication) -> Result<()> {
        self.db.set_setting(PUBLICATION_SETTING, &serde_json::to_string(publication)?)?;
        let _ = self.app.emit("creator-profile-stats-changed", ());
        Ok(())
    }

    // Only the trusted downloaded feed may update published statistics.
    // A local manual import never pretends to be the public repository.
    pub(crate) fn sync_profile_document(&self, bytes: &[u8], already_imported: bool, expected_version: u32, registry: Option<Vec<String>>) -> Result<SharedLinkSync> {
        let (mut doc, embedded_sites, version) = ProfileDocument::parse_wire(bytes)?;
        if version != expected_version { return Err(Error::other("Unexpected creator profile feed version")); }
        let sites = if version >= 2 {
            let registry = registry.ok_or_else(|| Error::other("Published creator site registry is unavailable"))?;
            if !site_registry_valid(&registry) || !registry.starts_with(&embedded_sites) || self.profile_publication()?.is_some_and(|p| p.version>=2 && !registry.starts_with(&p.sites)) {
                return Err(Error::other("Published site IDs changed or registry is stale; sync again later"));
            }
            registry
        } else { Vec::new() };
        let mut publication = ProfilePublication {
            counts: doc.counts(), bytes: bytes.len(), checked_at: 0, snapshot_hash: doc.digest()?, version, sites,
        };
        let result = if already_imported {
            SharedLinkSync { unchanged: true, ..Default::default() }
        } else {
            if version >= 2 {
                doc.booru_queries.retain(|r| shared_board(&r[2]));
                doc.booru_blacklist.retain(|r| shared_board(&r[2]));
            }
            self.import_profile_document(doc)?
        };
        publication.checked_at = crate::db::now();
        self.save_profile_publication(&publication)?;
        Ok(result)
    }

    fn profile_cache_stats(&self) -> Result<ProfileCacheStats> {
        let doc = self.creator_profile_document()?;
        let published = self.profile_publication()?;
        let digest = doc.digest()?;
        let matches_published = published.as_ref().is_some_and(|p| p.snapshot_hash == digest);
        let registry = published.as_ref().map(|p|p.sites.as_slice()).unwrap_or(&[]);
        let registered: BTreeSet<_> = registry.iter().cloned().collect();
        let mut supported = doc.referenced_sites();
        supported.extend(Booru::all().iter().filter(|b| b.def().group.is_none()).map(|b| format!("booru:{}",b.key())));
        supported.extend(SOCIAL_TARGETS.iter().map(|s|s.to_string()));
        let missing_site_ids = if published.as_ref().is_some_and(|p|p.version>=2) { supported.difference(&registered).cloned().collect() } else { Vec::new() };
        let local_bytes = doc.compact_bytes(registry)?.len();
        Ok(ProfileCacheStats { local: doc.counts(), published, matches_published, local_bytes, missing_site_ids })
    }

    fn import_profile_document(&self, doc: ProfileDocument) -> Result<SharedLinkSync> {
        let queries = checked_rows(doc.booru_queries,false)?;
        let blocked = checked_rows(doc.booru_blacklist,false)?;
        let names = checked_rows(doc.display_names,true)?;
        let socials = doc.social_queries.into_iter().map(|r| social_row(r).ok_or_else(|| Error::other("Invalid social mapping"))).collect::<Result<BTreeSet<_>>>()?;
        let social_blocks = doc.social_blacklist.into_iter().map(|r| social_row(r).ok_or_else(|| Error::other("Invalid social blacklist"))).collect::<Result<BTreeSet<_>>>()?;
        let mut anchors = BTreeSet::new();
        for r in &names {
            if !anchors.insert((&r[0],&r[1])) { return Err(Error::other("Conflicting profile display names")); }
        }
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        for [s,i,b,q] in &blocked { remember_block(&tx,s,i,b,q)?; }
        let mut queries_added = 0;
        for [s,i,b,q] in queries.difference(&blocked) {
            queries_added += tx.execute("INSERT OR IGNORE INTO creator_profile_queries
                SELECT ?1,?2,?3,?4 WHERE NOT EXISTS(
                    SELECT 1 FROM creator_profile_query_blacklist WHERE service=?1 AND creator_id=?2 AND booru=?3 AND query=?4)",
                params![s,i,b,q])?;
        }
        for row in &social_blocks { remember_social_block(&tx,row)?; }
        let mut social_added=0;
        for [s,i,target,identifier] in socials.difference(&social_blocks) {
            social_added += tx.execute("INSERT OR IGNORE INTO creator_profile_social_queries
                SELECT ?1,?2,?3,?4 WHERE NOT EXISTS(SELECT 1 FROM creator_profile_social_blacklist
                    WHERE service=?1 AND creator_id=?2 AND target=?3 AND identifier=?4)",params![s,i,target,identifier])?;
        }
        for [s,i,mode,value] in &names {
            tx.execute("INSERT INTO creator_profile_names VALUES(?1,?2,'shared',?3,?4)
                ON CONFLICT(service,creator_id,source) DO UPDATE SET mode=excluded.mode,value=excluded.value",params![s,i,mode,value])?;
        }
        // Rebuild graph + effective queries together; malformed links roll
        // back the entire import (including names and query tombstones).
        let mut result = accounts::apply_shared_links(&tx,SharedLinks {
            format: accounts::SHARED_FORMAT.into(),version:1,links:doc.links,blacklist:doc.blacklist,
        })?;
        result.queries_added = queries_added;
        result.queries_blacklisted = blocked.len();
        result.social_added = social_added;
        result.social_blacklisted = social_blocks.len();
        tx.commit()?;
        accounts::links_changed();
        let _ = self.app.emit("creator-links-changed",());
        Ok(result)
    }

    fn creator_profile_document(&self) -> Result<ProfileDocument> {
        let conn = self.db.conn()?;
        let tx = conn.unchecked_transaction()?;
        let links = accounts::read_shared_links(&tx)?;
        let read_queries = |sql: &str| -> Result<BTreeSet<Row>> {
            let mut st = tx.prepare(sql)?;
            let rows = st.query_map([],|r| Ok([r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?]))?
                .collect::<rusqlite::Result<Vec<Row>>>()?;
            // Local custom boards and private/invalid strings have no place
            // in the public feed. Only actual user mappings are read here.
            Ok(rows.into_iter().filter_map(query_row).collect())
        };
        let blocked = read_queries("SELECT service,creator_id,booru,query FROM creator_profile_query_blacklist")?;
        let mut candidates = read_queries("SELECT service,creator_id,booru,query FROM creator_profile_queries")?;
        for mut row in read_queries("SELECT service,creator_id,booru,search FROM booru_creators WHERE source='user' AND search IS NOT NULL")? {
            row[1]=canonical_id(&tx,&row[0],&row[1])?;
            if let Some(row)=query_row(row) { candidates.insert(row); }
        }
        let query_rows = candidates.difference(&blocked).cloned().collect();
        let read_social = |table:&str| -> Result<BTreeSet<Row>> {
            let mut st=tx.prepare(&format!("SELECT service,creator_id,target,identifier FROM {table}"))?;
            let rows=st.query_map([],|r| Ok([r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?]))?.collect::<rusqlite::Result<Vec<Row>>>()?;
            Ok(rows.into_iter().filter_map(social_row).collect())
        };
        let social_blacklist = read_social("creator_profile_social_blacklist")?;
        let social_queries = read_social("creator_profile_social_queries")?.difference(&social_blacklist).cloned().collect();
        let mut by_account = BTreeMap::new();
        {
            let mut stmt = tx.prepare("SELECT service,creator_id,mode,value FROM creator_profile_names
                ORDER BY source='user' DESC, service,creator_id")?;
            for row in stmt.query_map([],|r| Ok([r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?]))? {
                if let Some(row) = name_row(row?) {
                    by_account.entry((row[0].clone(),row[1].clone())).or_insert(row);
                }
            }
        }
        tx.commit()?;
        let doc = ProfileDocument {
            format:PROFILE_FORMAT.into(),version:1,links:links.links,blacklist:links.blacklist,
            booru_queries:query_rows,booru_blacklist:blocked.into_iter().collect(),
            display_names:by_account.into_values().collect(), social_queries, social_blacklist:social_blacklist.into_iter().collect(),
        };
        doc.check_size()?;
        Ok(doc)
    }

    #[cfg(test)]
    fn creator_profile_snapshot(&self) -> Result<Vec<u8>> {
        let doc = self.creator_profile_document()?;
        let publication = self.profile_publication()?;
        doc.compact_bytes(publication.as_ref().map(|p|p.sites.as_slice()).unwrap_or(&[]))
    }

    pub(crate) fn creator_profile_contribution_snapshot(&self) -> Result<(Vec<u8>, usize)> {
        let publication = self.profile_publication()?.filter(|p| p.version>=2)
            .ok_or_else(|| Error::other("Sync the published numeric site registry before sharing creator profiles"))?;
        let mut doc = self.creator_profile_document()?;
        let mut excluded = doc.retain_registered(&publication.sites);
        if publication.version==2 {
            // An old repository cannot receive v3 social rows; keep them local.
            excluded += doc.social_queries.len()+doc.social_blacklist.len();
            doc.social_queries.clear(); doc.social_blacklist.clear();
        }
        Ok((doc.compact_bytes_version(&publication.sites,publication.version)?, excluded))
    }

    fn block_profile_query(&self, service:&str,id:&str,booru:&str,query:&str) -> Result<()> {
        let query = query.split_whitespace().collect::<Vec<_>>().join(" ");
        if query.is_empty() || !accounts::valid_key(service,id) || Booru::parse(booru).is_none() {
            return Err(Error::other("Invalid creator query"));
        }
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        remember_local_block(&tx,service,id,booru,&query)?;
        reconcile_accounts(&tx,&[(service.into(),id.into())])?;
        tx.commit()?;
        let _ = self.app.emit("creator-links-changed",());
        Ok(())
    }

    fn set_profile_social(&self, service:&str,id:&str,target:&str,identifier:&str,block:bool) -> Result<()> {
        let mut identifier=identifier.trim();
        if target!="social:pixiv" { identifier=identifier.strip_prefix('@').unwrap_or(identifier); }
        let row=social_row([service.into(),id.into(),target.into(),identifier.into()])
            .ok_or_else(|| Error::other("Enter a valid public social handle or numeric Pixiv user ID (not a URL)"))?;
        let mut conn=self.db.conn()?;
        let tx=conn.write_transaction()?;
        let [s,i,target,identifier]=row;
        let canonical=canonical_id(&tx,&s,&i)?;
        if block {
            remember_social_block(&tx,&[s.clone(),i.clone(),target.clone(),identifier.clone()])?;
            if canonical!=i { remember_social_block(&tx,&[s,canonical,target,identifier])?; }
        } else {
            let members=mapping_members(&tx,&s,&i)?;
            if social_rows_for(&tx,"creator_profile_social_blacklist",&members)?.iter().any(|r|r[2]==target && r[3]==identifier) {
                return Err(Error::other("This public social identifier was blacklisted for the creator"));
            }
            tx.execute("INSERT OR IGNORE INTO creator_profile_social_queries VALUES (?1,?2,?3,?4)",params![s,canonical,target,identifier])?;
        }
        tx.commit()?;
        let _=self.app.emit("creator-links-changed",());
        Ok(())
    }

    fn set_profile_name(&self, service:&str,id:&str,mode:Option<String>,value:Option<String>) -> Result<()> {
        if !accounts::valid_key(service,id) { return Err(Error::other("Invalid creator account")); }
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        match mode {
            None => { tx.execute("DELETE FROM creator_profile_names WHERE service=?1 AND creator_id=?2 AND source='user'",params![service,id])?; }
            Some(mode) => {
                let [s,i,mode,value] = name_row([service.into(),id.into(),mode,value.unwrap_or_default()])
                    .ok_or_else(|| Error::other("Invalid display name"))?;
                if mode == "account" {
                    let (a,b) = account_ref(&value).expect("validated account");
                    if !accounts::self_group(&tx,&s,&i)?.iter().any(|(s,i)| s==a && i==b) {
                        return Err(Error::other("Choose an account in this creator's profile"));
                    }
                }
                tx.execute("INSERT INTO creator_profile_names VALUES(?1,?2,'user',?3,?4)
                    ON CONFLICT(service,creator_id,source) DO UPDATE SET mode=excluded.mode,value=excluded.value",params![s,i,mode,value])?;
            }
        }
        tx.commit()?;
        let _=self.app.emit("creator-links-changed",());
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
struct ProfileAccount {
    service: String,
    id: String,
    name: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all="camelCase")]
struct ProfileQuery {
    service: String,
    creator_id: String,
    booru: String,
    query: String,
}

impl From<Row> for ProfileQuery {
    fn from([service,creator_id,booru,query]: Row) -> Self {
        Self { service,creator_id,booru,query }
    }
}

#[derive(Clone,Debug,Serialize,PartialEq,Eq,PartialOrd,Ord)]
#[serde(rename_all="camelCase")]
pub struct ProfileSocial {
    service:String,
    creator_id:String,
    target:String,
    identifier:String,
}
impl From<Row> for ProfileSocial {
    fn from([service,creator_id,target,identifier]:Row) -> Self { Self{service,creator_id,target,identifier} }
}

#[derive(Clone,Debug,Serialize)]
struct DisplayName {
    mode: String,
    value: String,
}

#[derive(Serialize)]
#[serde(rename_all="camelCase")]
struct Profile {
    service: String,
    creator_id: String,
    name: String,
    accounts: Vec<ProfileAccount>,
    booru_queries: BTreeSet<ProfileQuery>,
    blocked_accounts: Vec<ProfileAccount>,
    blocked_queries: BTreeSet<ProfileQuery>,
    social_queries: BTreeSet<ProfileSocial>,
    blocked_socials: BTreeSet<ProfileSocial>,
    display_name: Option<DisplayName>,
}

#[derive(Serialize)]
#[serde(rename_all="camelCase")]
pub struct ProfilePage {
    items: Vec<Profile>,
    total: usize,
    has_more: bool,
}

fn profile_matches(p: &Profile, token: &str) -> bool {
    let (negated,t) = token.strip_prefix('-').map_or((false,token),|t|(true,t));
    let link = |s:&str| p.accounts.iter().any(|a| a.service==s);
    let booru = |s:&str| p.booru_queries.iter().any(|q| q.booru==s);
    let social = |s:&str| p.social_queries.iter().any(|q| q.target==s);
    let matched = match t.split_once(':') {
        Some(("link",s)) => link(s),
        Some(("booru",s)) => booru(s),
        Some(("social",s)) => social(&format!("social:{s}")),
        Some(("missing",s)) => !link(s) && !booru(s) && !social(s),
        Some(("blocked",s)) => p.blocked_accounts.iter().any(|a| a.service==s) || p.blocked_queries.iter().any(|q| q.booru==s) || p.blocked_socials.iter().any(|q|q.target==s),
        _ => p.name.to_lowercase().contains(t) || p.accounts.iter().any(|a|
            a.name.to_lowercase().contains(t) || a.id.to_lowercase().contains(t) || a.service.contains(t))
            || p.booru_queries.iter().any(|q| q.query.to_lowercase().contains(t))
            || p.social_queries.iter().any(|q|q.identifier.contains(t)),
    };
    matched != negated
}

fn list_profiles(conn: &Connection, query: &str, offset: usize, limit: usize) -> Result<ProfilePage> {
    // ponytail: read only mapped identities (not the potentially enormous
    // creator directory); build groups once per explicit/filter request and
    // return a bounded page. Add indexed page search if measured necessary.
    let mut stmt = conn.prepare(
        "WITH ids(service,id) AS (
            SELECT service,creator_id FROM linked_accounts UNION SELECT other_service,other_id FROM linked_accounts
            UNION SELECT service,creator_id FROM removed_links UNION SELECT other_service,other_id FROM removed_links
            UNION SELECT service,creator_id FROM booru_creators WHERE search IS NOT NULL AND source<>'shared'
            UNION SELECT service,creator_id FROM creator_profile_queries
            UNION SELECT service,creator_id FROM creator_profile_query_blacklist
            UNION SELECT service,creator_id FROM creator_profile_names
            UNION SELECT service,creator_id FROM creator_profile_social_queries
            UNION SELECT service,creator_id FROM creator_profile_social_blacklist
        ) SELECT i.service,i.id,COALESCE(g.grp,i.service||':'||i.id),
            COALESCE((SELECT COALESCE(NULLIF(c.display_name,''),NULLIF(c.name,'')) FROM creators c
                 WHERE c.service=i.service AND c.id=i.id AND COALESCE(c.name,'')<>'' ORDER BY c.site LIMIT 1),
                (SELECT other_name FROM linked_accounts l WHERE l.other_service=i.service AND l.other_id=i.id
                 AND COALESCE(other_name,'')<>'' ORDER BY l.service,l.creator_id LIMIT 1),i.id)
           FROM ids i LEFT JOIN account_groups g ON g.service=i.service AND g.creator_id=i.id
           ORDER BY i.service,i.id"
    )?;
    let mut groups = BTreeMap::<String,Profile>::new();
    let mut account_map = HashMap::<Account,(String,ProfileAccount)>::new();
    for row in stmt.query_map([],|r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?)))? {
        let (service,id,group,name) = row?;
        let a = ProfileAccount{service:service.clone(),id:id.clone(),name:name.clone()};
        account_map.insert((service.clone(),id.clone()),(group.clone(),a.clone()));
        groups.entry(group).or_insert_with(|| Profile {
            service,creator_id:id,name,accounts:vec![],booru_queries:BTreeSet::new(),
            blocked_accounts:vec![],blocked_queries:BTreeSet::new(),social_queries:BTreeSet::new(),blocked_socials:BTreeSet::new(),display_name:None,
        }).accounts.push(a);
    }
    drop(stmt);
    let mut stmt=conn.prepare("SELECT service,creator_id,booru,search FROM booru_creators WHERE search IS NOT NULL AND source<>'shared'
        UNION SELECT service,creator_id,booru,query FROM creator_profile_queries")?;
    for row in stmt.query_map([],|r| Ok([r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?]))? {
        let row:Row=row?;
        if let Some((g,_))=account_map.get(&(row[0].clone(),row[1].clone())) {
            if let Some(p)=groups.get_mut(g) { p.booru_queries.insert(row.into()); }
        }
    }
    drop(stmt);
    let mut stmt=conn.prepare("SELECT service,creator_id,booru,query FROM creator_profile_query_blacklist")?;
    for row in stmt.query_map([],|r| Ok([r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?]))? {
        let row:Row=row?;
        if let Some((g,_))=account_map.get(&(row[0].clone(),row[1].clone())) {
            if let Some(p)=groups.get_mut(g) { p.blocked_queries.insert(row.into()); }
        }
    }
    drop(stmt);
    for (table,blocked) in [("creator_profile_social_queries",false),("creator_profile_social_blacklist",true)] {
        let mut stmt=conn.prepare(&format!("SELECT service,creator_id,target,identifier FROM {table}"))?;
        for row in stmt.query_map([],|r|Ok([r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?]))? {
            let Some(row)=social_row(row?) else { continue; };
            if let Some((g,_))=account_map.get(&(row[0].clone(),row[1].clone())) {
                if let Some(p)=groups.get_mut(g) {
                    if blocked { p.blocked_socials.insert(row.into()); }
                    else { p.social_queries.insert(row.into()); }
                }
            }
        }
    }
    let mut stmt=conn.prepare("SELECT service,creator_id,other_service,other_id FROM removed_links
        UNION SELECT other_service,other_id,service,creator_id FROM removed_links")?;
    for row in stmt.query_map([],|r| Ok([r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?]))? {
        let [s,i,other,oid]:Row=row?;
        if let (Some((g,_)),Some((og,a)))=(account_map.get(&(s,i)),account_map.get(&(other,oid))) {
            if g!=og {
                if let Some(p)=groups.get_mut(g) {
                    if !p.blocked_accounts.iter().any(|b| b.service==a.service && b.id==a.id) { p.blocked_accounts.push(a.clone()); }
                }
            }
        }
    }
    drop(stmt);
    let mut stmt=conn.prepare("SELECT service,creator_id,mode,value FROM creator_profile_names
        ORDER BY source='user' DESC,service,creator_id")?;
    for row in stmt.query_map([],|r| Ok([r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?]))? {
        let [s,i,mode,value]:Row=row?;
        if let Some((g,_))=account_map.get(&(s,i)) {
            if let Some(p)=groups.get_mut(g) {
                if p.display_name.is_some() { continue; }
                if mode=="text" { p.name=value.clone(); }
                else if let Some((s,i))=account_ref(&value) {
                    if let Some((og,a))=account_map.get(&(s.into(),i.into())) {
                        if og==g { p.name=a.name.clone(); }
                    }
                }
                p.display_name=Some(DisplayName{mode,value});
            }
        }
    }
    let tokens=query.to_lowercase();
    let mut matches:Vec<_>=groups.into_values().filter_map(|mut p| {
        let blocked:BTreeSet<_>=p.blocked_queries.iter().map(|q|(&q.booru,&q.query)).collect();
        p.booru_queries.retain(|q| !blocked.contains(&(&q.booru,&q.query)));
        // Keep each query once in a profile, but its exact account identity
        // remains available for an explicit block.
        let mut seen=BTreeSet::new();
        p.booru_queries.retain(|q| seen.insert((q.booru.clone(),q.query.clone())));
        let social_blocks:BTreeSet<_>=p.blocked_socials.iter().map(|q|(&q.target,&q.identifier)).collect();
        let mut social_seen=BTreeSet::new();
        p.social_queries.retain(|q| !social_blocks.contains(&(&q.target,&q.identifier))
            && social_seen.insert((q.target.clone(),q.identifier.clone())));
        tokens.split_whitespace().all(|t|profile_matches(&p,t)).then_some(p)
    }).collect();
    matches.sort_by(|a,b|a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(||(&a.service,&a.creator_id).cmp(&(&b.service,&b.creator_id))));
    let total=matches.len();
    let limit=limit.clamp(1,200);
    Ok(ProfilePage{items:matches.into_iter().skip(offset).take(limit).collect(),total,has_more:offset.saturating_add(limit)<total})
}

#[tauri::command]
pub async fn creator_profiles_list(core: State<'_,Arc<Core>>, query: String, offset:usize, limit:usize) -> Result<ProfilePage> {
    let core=core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn=core.db.conn()?;
        let tx=conn.unchecked_transaction()?;
        let page=list_profiles(&tx,&query,offset,limit)?;
        tx.commit()?;
        Ok(page)
    }).await.map_err(|e|Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn creator_profile_block_query(core: State<'_,Arc<Core>>, service:String,creator_id:String,booru:String,query:String) -> Result<()> {
    core.block_profile_query(&service,&creator_id,&booru,&query)
}

#[tauri::command]
pub async fn creator_profile_set_social(core: State<'_,Arc<Core>>,service:String,creator_id:String,target:String,identifier:String,block:bool) -> Result<()> {
    core.set_profile_social(&service,&creator_id,&target,&identifier,block)
}

#[tauri::command]
pub async fn creator_profile_social_links(core: State<'_,Arc<Core>>,service:String,creator_id:String) -> Result<Vec<ProfileSocial>> {
    let core=core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn=core.db.conn()?;
        effective_social_rows(&conn,&service,&creator_id)
    }).await.map_err(|e|Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn creator_profile_set_name(core: State<'_,Arc<Core>>, service:String,creator_id:String,mode:Option<String>,value:Option<String>) -> Result<()> {
    core.set_profile_name(&service,&creator_id,mode,value)
}

#[tauri::command]
pub async fn creator_profile_cache_stats(core: State<'_, Arc<Core>>) -> Result<ProfileCacheStats> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.profile_cache_stats())
        .await.map_err(|e| Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn export_creator_profiles(core: State<'_,Arc<Core>>,path:String) -> Result<ProfileCounts> {
    let core=core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        use std::io::Write;
        let doc=core.creator_profile_document()?;
        let publication=core.profile_publication()?;
        let bytes=doc.compact_bytes(publication.as_ref().map(|p|p.sites.as_slice()).unwrap_or(&[]))?;
        let path=std::path::Path::new(&path);
        let parent=path.parent().filter(|p|!p.as_os_str().is_empty()).unwrap_or_else(||std::path::Path::new("."));
        let mut temp=tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|e|e.error)?;
        Ok(doc.counts())
    }).await.map_err(|e|Error::other(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use r2d2_sqlite::rusqlite::OptionalExtension;

    fn core() -> (Core,tempfile::TempDir) {
        let tmp=tempfile::tempdir().unwrap();
        let app=tauri::test::mock_app();
        let db=crate::db::Db::open(&tmp.path().join("test.db")).unwrap();
        let http=Arc::new(crate::http::Http::new(db.clone()).unwrap());
        (Core::new(app.handle().clone(),db,http,crate::settings::Settings::default(),
            crate::storage::Dirs::for_test(tmp.path())),tmp)
    }
    fn effective(core:&Core,s:&str,i:&str,b:&str)->Option<String> {
        core.db.conn().unwrap().query_row("SELECT search FROM booru_creators
            WHERE service=?1 AND creator_id=?2 AND booru=?3",params![s,i,b],|r|r.get(0)).optional().unwrap()
    }

    #[tokio::test]
    async fn profile_cache_preserves_manual_mapping_and_strict_query_blocks() {
        let (core,_tmp)=core();
        {
            let conn=core.db.conn().unwrap();
            conn.execute_batch("INSERT INTO creator_links VALUES ('cumst','patreon','vanity','pawchive','100',1);
                INSERT INTO creator_links VALUES ('pawchive','patreon','100','cumst','vanity',1);
                INSERT INTO creators(site,service,id,name) VALUES('pawchive','patreon','100','Local private name'),
                     ('pawchive','fanbox','f','Linked display');
                INSERT INTO booru_creators(service,creator_id,booru,search,source,checked_at) VALUES
                     ('patreon','100','e621','wrong','user',1),
                     ('patreon','100','safebooru','explicit','user',1),
                     ('patreon','100','gelbooru','never-export-this-guess','name',1);").unwrap();
        }
        let bytes=br#"{"format":"argonaut-creator-profiles","version":1,"links":[["patreon","100","fanbox","f"]],"blacklist":[],
          "booru_queries":[["patreon","100","danbooru","artist_a"],["patreon","100","danbooru","artist_b"],
           ["patreon","100","e621","wrong"],["patreon","100","safebooru","shared_other"]],
          "booru_blacklist":[["patreon","100","e621","wrong"]],
          "display_names":[["fanbox","f","account","patreon:100"]]}"#;
        let result=core.import_creator_profiles(bytes).unwrap();
        assert_eq!(result.queries_added,3);
        assert_eq!(effective(&core,"patreon","100","danbooru").as_deref(),Some("artist_a"));
        assert_eq!(effective(&core,"patreon","vanity","danbooru").as_deref(),Some("artist_a"));
        assert_eq!(effective(&core,"fanbox","f","danbooru").as_deref(),Some("artist_a"));
        assert_eq!(effective(&core,"patreon","100","safebooru").as_deref(),Some("explicit"));
        assert_eq!(effective(&core,"patreon","100","e621"),None);
        core.block_profile_query("patreon","vanity","danbooru","artist_a").unwrap();
        assert_eq!(effective(&core,"patreon","100","danbooru").as_deref(),Some("artist_b"));
        assert!(core.set_creator_booru_search("patreon","100",Booru::parse("danbooru").unwrap(),
            Some("artist_a".into()),&[]).await.is_err());
        core.import_creator_profiles(bytes).unwrap();
        assert_eq!(effective(&core,"patreon","100","danbooru").as_deref(),Some("artist_b"));
        let exported=core.creator_profile_snapshot().unwrap();
        let json=String::from_utf8(exported.clone()).unwrap();
        assert!(!json.contains("Local private name"));
        assert!(!json.contains("never-export-this-guess"));
        let doc=ProfileDocument::parse(&exported).unwrap();
        assert!(doc.booru_queries.iter().all(|x|x[3]!="artist_a"));
        assert!(doc.booru_blacklist.iter().any(|x|x[1]=="100" && x[3]=="artist_a"));
        let conn=core.db.conn().unwrap();
        let page=list_profiles(&conn,"link:fanbox booru:danbooru missing:e621",0,10).unwrap();
        assert_eq!(page.total,1);
        assert_eq!(page.items[0].name,"Local private name");
        drop(conn);
        core.set_profile_name("fanbox","f",Some("text".into()),Some("Public Custom".into())).unwrap();
        assert!(String::from_utf8(core.creator_profile_snapshot().unwrap()).unwrap().contains("Public Custom"));
        let before=core.creator_profile_snapshot().unwrap();
        let malformed=br#"{"format":"argonaut-creator-profiles","version":1,"links":[["invalid service","1","patreon","2"]],"blacklist":[],
           "booru_queries":[["patreon","100","danbooru","valid_name"]],"booru_blacklist":[]}"#;
        assert!(core.import_creator_profiles(malformed).is_err());
        assert_eq!(core.creator_profile_snapshot().unwrap(),before);
    }

    #[tokio::test]
    async fn publication_stats_track_the_download_not_local_imports_or_counts_alone() {
        let (core, _tmp) = core();
        let bytes = b"{\"format\":\"argonaut-creator-profiles\",\"version\":1,\"links\":[],\"blacklist\":[],\"booru_queries\":[],\"booru_blacklist\":[],\"display_names\":[[\"patreon\",\"100\",\"text\",\"Original public name\"]]}\n";
        // Manual import has local counts but cannot establish published status.
        core.import_creator_profiles(bytes).unwrap();
        assert!(core.profile_cache_stats().unwrap().published.is_none());
        // An upgraded client already imported this hash but hadn't saved stats.
        assert!(core.sync_profile_document(bytes, true, 1, None).unwrap().unchanged);
        let stats = core.profile_cache_stats().unwrap();
        assert!(stats.matches_published);
        let published = stats.published.unwrap();
        assert_eq!(published.counts.display_names, 1);
        assert_eq!(published.bytes, bytes.len());
        assert!(published.checked_at > 0);
        core.touch_profile_publication(None).unwrap();
        core.set_profile_name("patreon", "100", Some("text".into()), Some("Corrected public name".into())).unwrap();
        let stats = core.profile_cache_stats().unwrap();
        assert_eq!(stats.local.display_names, 1);
        assert!(!stats.matches_published); // Equal counts alone don't prove equality.
        assert!(core.sync_profile_document(b"invalid", false, 1, None).is_err());
        assert_eq!(core.profile_publication().unwrap().unwrap().snapshot_hash, published.snapshot_hash);
    }

    #[tokio::test]
    async fn compact_registry_groups_queries_and_excludes_unregistered_rows() {
        let (core, _tmp) = core();
        let registry: Vec<String> = ["service:patreon","booru:danbooru","service:fanbox","booru:e621"].into_iter().map(str::to_owned).collect();
        assert_eq!(decode_site_registry(br#"{"1":"service:patreon","2":"booru:danbooru","3":"service:fanbox","4":"booru:e621"}"#).unwrap(), registry);
        assert!(decode_site_registry(br#"{"1":"service:patreon","3":"booru:danbooru"}"#).is_err());
        assert!(decode_site_registry(br#"{"01":"service:patreon"}"#).is_err());
        let doc = ProfileDocument::parse(br#"{"format":"argonaut-creator-profiles","version":1,"links":[["fanbox","2","patreon","1"]],"blacklist":[],"booru_queries":[["patreon","1","danbooru","artist"],["patreon","1","e621","artist"]],"booru_blacklist":[["patreon","1","e621","wrong_artist"]],"display_names":[["patreon","1","account","fanbox:2"]]}"#).unwrap();
        let raw = doc.compact_bytes(&registry).unwrap();
        let compact: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(compact["links"], serde_json::json!([[3,"2",1,"1"]]));
        assert_eq!(compact["queries"], serde_json::json!([[1,"1","artist",[2,4]]]));
        assert_eq!(compact["query_blacklist"], serde_json::json!([[1,"1","wrong_artist",[4]]]));
        assert_eq!(compact["display_names"], serde_json::json!([[1,"1","account",[3,"2"]]]));
        assert_eq!(ProfileDocument::parse(&raw).unwrap().digest().unwrap(),doc.digest().unwrap());
        let mut invalid = compact.clone(); invalid["queries"][0][3] = serde_json::json!([2,2]);
        assert!(ProfileDocument::parse(&serde_json::to_vec(&invalid).unwrap()).is_err());
        let mut invalid = compact.clone(); invalid["queries"][0][3] = serde_json::json!([1]);
        assert!(ProfileDocument::parse(&serde_json::to_vec(&invalid).unwrap()).is_err());
        let mut newer_registry = registry.clone(); newer_registry.push("service:gumroad".into());
        core.sync_profile_document(&raw,false,2,Some(newer_registry.clone())).unwrap();
        assert!(core.profile_cache_stats().unwrap().matches_published);
        assert!(core.touch_profile_publication(Some(registry.clone())).is_err());
        let mut latest = newer_registry.clone(); latest.push("booru:newsite".into()); latest.push("social:x".into());
        core.touch_profile_publication(Some(latest.clone())).unwrap();
        assert_eq!(core.profile_publication().unwrap().unwrap().sites,latest);
        core.set_profile_name("newservice","1",Some("text".into()),Some("Local test".into())).unwrap();
        let (contribution, excluded) = core.creator_profile_contribution_snapshot().unwrap();
        assert_eq!(excluded,1);
        let upload: serde_json::Value = serde_json::from_slice(&contribution).unwrap();
        assert_eq!(upload["sites"], serde_json::json!(latest));
        assert_eq!(upload["queries"],compact["queries"]);
        assert!(ProfileDocument::parse(&contribution).is_ok());
        assert_eq!(upload["display_names"],compact["display_names"]);
        assert!(core.profile_cache_stats().unwrap().missing_site_ids.contains(&"service:newservice".into()));
        assert!(String::from_utf8(core.creator_profile_snapshot().unwrap()).unwrap().contains("Local test"));
    }

    #[tokio::test]
    async fn v3_social_mappings_are_typed_persistent_and_never_erased_by_v2() {
        let (core,_tmp)=core();
        let registry:Vec<String>=["service:patreon","service:fanbox","booru:danbooru","social:x",
            "social:instagram","social:pixiv","social:bluesky","social:deviantart"].into_iter().map(str::to_owned).collect();
        let raw=serde_json::to_vec(&serde_json::json!({
            "format":"argonaut-creator-profiles","version":3,"sites":&registry,
            "links":[[2,"f",1,"100"]],"blacklist":[],
            "queries":[[1,"100","artist",[3,4,5]],[1,"100","123",[6]]],
            "query_blacklist":[[1,"100","bad_account",[4]]],"display_names":[]
        })).unwrap();
        // Group ordering is by exact decoded query; the numeric string sorts first.
        let mut wire:serde_json::Value=serde_json::from_slice(&raw).unwrap();
        wire["queries"].as_array_mut().unwrap().swap(0,1);
        let raw=serde_json::to_vec(&wire).unwrap();
        let result=core.sync_profile_document(&raw,false,3,Some(registry.clone())).unwrap();
        assert_eq!(result.social_added,3);
        assert_eq!(result.social_blacklisted,1);
        let stats=core.profile_cache_stats().unwrap();
        assert_eq!(stats.local.social_queries,3);
        assert_eq!(stats.published.as_ref().unwrap().counts.social_blacklist,1);
        assert!(stats.matches_published);
        assert_eq!(effective(&core,"patreon","100","danbooru").as_deref(),Some("artist"));
        assert!(effective_social_rows(&core.db.conn().unwrap(),"fanbox","f").unwrap().iter().any(|r|r.target=="social:pixiv" && r.identifier=="123"));

        // Remove only X's exact mapping; the same query text on Instagram and
        // Danbooru remains valid. A repeated stale import cannot re-add X.
        core.set_profile_social("patreon","100","social:x","Artist",true).unwrap();
        core.import_creator_profiles(&raw).unwrap();
        let retained=effective_social_rows(&core.db.conn().unwrap(),"fanbox","f").unwrap();
        assert!(!retained.iter().any(|r|r.target=="social:x" && r.identifier=="artist"));
        assert!(retained.iter().any(|r|r.target=="social:instagram" && r.identifier=="artist"));
        assert_eq!(effective(&core,"patreon","100","danbooru").as_deref(),Some("artist"));
        assert!(core.set_profile_social("fanbox","f","social:x","artist",false).is_err());
        core.set_profile_social("fanbox","f","social:bluesky","Artist.Example.Com",false).unwrap();
        assert!(core.set_profile_social("fanbox","f","social:x","https://example.invalid/",false).is_err());
        assert!(!core.profile_cache_stats().unwrap().matches_published);
        let doc=core.creator_profile_document().unwrap();
        // No social data is sent to an old v2 feed, even when the standalone
        // registry already contains social targets. V2 import is additive.
        let v2=ProfileDocument::parse(&raw).unwrap().compact_bytes_version(&registry,2).unwrap();
        core.sync_profile_document(&v2,false,2,Some(registry.clone())).unwrap();
        assert_eq!(core.creator_profile_document().unwrap().digest().unwrap(),doc.digest().unwrap());
        let (upload,excluded)=core.creator_profile_contribution_snapshot().unwrap();
        let (projected,_,version)=ProfileDocument::parse_wire(&upload).unwrap();
        assert_eq!(version,2);assert_eq!(projected.counts().social_queries,0);
        assert_eq!(excluded,doc.counts().social_queries+doc.counts().social_blacklist);
        let conn=core.db.conn().unwrap();
        let page=list_profiles(&conn,"social:bluesky blocked:social:x",0,10).unwrap();
        assert_eq!(page.total,1);
        assert!(page.items[0].social_queries.iter().any(|r|r.identifier=="artist.example.com"));
        assert_eq!(page.items[0].blocked_socials.len(),2);
    }

    #[test]
    fn social_identifier_validation_and_canonical_v3_targets() {
        for (target,identifier,valid) in [
            ("social:x","Artist",true),("social:x","@artist",false),
            ("social:bluesky","artist.example.com",true),("social:bluesky","artist..com",false),
            ("social:instagram","name.part",true),("social:instagram","name..part",false),
            ("social:deviantart","artist-name",true),("social:deviantart","artist-",false),
            ("social:pixiv","123",true),("social:pixiv","001",false),
            ("social:x","https://example.invalid",false),
        ] {
            assert_eq!(social_row(["patreon".into(),"1".into(),target.into(),identifier.into()]).is_some(),valid,"{target} {identifier}");
        }
        let invalid=br#"{"format":"argonaut-creator-profiles","version":2,"sites":["service:patreon","social:x"],"links":[],"blacklist":[],"queries":[[1,"1","artist",[2]]],"query_blacklist":[],"display_names":[]}"#;
        assert!(ProfileDocument::parse(invalid).is_err());
        let invalid=br#"{"format":"argonaut-creator-profiles","version":1,"links":[],"blacklist":[],"booru_queries":[],"booru_blacklist":[],"social_queries":[["patreon","1","social:x","artist"]]}"#;
        assert!(ProfileDocument::parse(invalid).is_err());
    }

    #[test]
    fn public_profile_validation_rejects_urls_tokens_and_custom_boards() {
        for q in ["https://secret.example","foo token=abc","a\nb",""] {
            assert!(query_row(["patreon".into(),"1".into(),"danbooru".into(),q.into()]).is_none());
        }
        assert!(query_row(["patreon".into(),"1".into(),"borg-example".into(),"artist".into()]).is_none());
        assert_eq!(query_row(["patreon".into(),"1".into(),"danbooru".into(),"  Artist  tag  ".into()]).unwrap()[3],"Artist tag");
    }
}
