//! Shared creator profiles. Only explicit local mappings and reviewed public
//! data are exported; creator directory names, follows and search history are
//! never added to a contribution.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use r2d2_sqlite::rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, State};

use crate::accounts::{self, SharedLinks, SharedLinkSync, MAX_LINK_BYTES, MAX_LINK_EDGES};
use crate::boorus::Booru;
use crate::core::Core;
use crate::error::{Error, Result};

pub(crate) const PROFILE_FORMAT: &str = "argonaut-creator-profiles";
pub(crate) const PROFILE_URL: &str =
    "https://raw.githubusercontent.com/The-Nautilus-Society/Argonaut-Cache/main/creator-links/creator_profiles.json";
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
}

impl ProfileDocument {
    fn check_size(&self) -> Result<()> {
        if self.format != PROFILE_FORMAT || self.version != 1
            || self.links.len() + self.blacklist.len() + self.booru_queries.len()
                + self.booru_blacklist.len() + self.display_names.len() > MAX_LINK_EDGES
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
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileCounts {
    links: usize,
    blacklist: usize,
    booru_queries: usize,
    booru_blacklist: usize,
    display_names: usize,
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
        if bytes.len() > MAX_LINK_BYTES { return Err(Error::other("Creator profile cache is too large")); }
        let doc: ProfileDocument = serde_json::from_slice(bytes)?;
        doc.check_size()?;
        let queries = checked_rows(doc.booru_queries,false)?;
        let blocked = checked_rows(doc.booru_blacklist,false)?;
        let names = checked_rows(doc.display_names,true)?;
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
            display_names:by_account.into_values().collect(),
        };
        doc.check_size()?;
        Ok(doc)
    }

    pub(crate) fn creator_profile_snapshot(&self) -> Result<Vec<u8>> {
        let doc = self.creator_profile_document()?;
        let bytes = serde_json::to_vec(&doc)?;
        if bytes.len() > MAX_LINK_BYTES { return Err(Error::other("Creator profile cache is too large")); }
        Ok(bytes)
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
    let matched = match t.split_once(':') {
        Some(("link",s)) => link(s),
        Some(("booru",s)) => booru(s),
        Some(("missing",s)) => !link(s) && !booru(s),
        Some(("blocked",s)) => p.blocked_accounts.iter().any(|a| a.service==s) || p.blocked_queries.iter().any(|q| q.booru==s),
        _ => p.name.to_lowercase().contains(t) || p.accounts.iter().any(|a|
            a.name.to_lowercase().contains(t) || a.id.to_lowercase().contains(t) || a.service.contains(t))
            || p.booru_queries.iter().any(|q| q.query.to_lowercase().contains(t)),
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
            blocked_accounts:vec![],blocked_queries:BTreeSet::new(),display_name:None,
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
pub async fn creator_profile_set_name(core: State<'_,Arc<Core>>, service:String,creator_id:String,mode:Option<String>,value:Option<String>) -> Result<()> {
    core.set_profile_name(&service,&creator_id,mode,value)
}

#[tauri::command]
pub async fn export_creator_profiles(core: State<'_,Arc<Core>>,path:String) -> Result<ProfileCounts> {
    let core=core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        use std::io::Write;
        let doc=core.creator_profile_document()?;
        let bytes=serde_json::to_vec(&doc)?;
        if bytes.len()>MAX_LINK_BYTES { return Err(Error::other("Creator profile cache is too large")); }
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
        let doc:ProfileDocument=serde_json::from_slice(&exported).unwrap();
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

    #[test]
    fn public_profile_validation_rejects_urls_tokens_and_custom_boards() {
        for q in ["https://secret.example","foo token=abc","a\nb",""] {
            assert!(query_row(["patreon".into(),"1".into(),"danbooru".into(),q.into()]).is_none());
        }
        assert!(query_row(["patreon".into(),"1".into(),"borg-example".into(),"artist".into()]).is_none());
        assert_eq!(query_row(["patreon".into(),"1".into(),"danbooru".into(),"  Artist  tag  ".into()]).unwrap()[3],"Artist tag");
    }
}
