//! "All sites": the creator list and the post feed of every site switched on
//! in Sites & services, merged into one.
//!
//! Creators: one entry per creator, however many sites have them. Kemono,
//! Coomer and Pawchive share the platform's own creator IDs; cum.st copies
//! join a creator through the cross-site matches StashDDL has found
//! (`creator_links`). Grouping a few hundred thousand index rows takes a
//! moment, so each search's grouped order is kept in memory and paged
//! through until the index or the matches change.
//!
//! Posts: each site's feed, merged newest first. The same post on several
//! sites (same platform post ID) is listed once.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use r2d2_sqlite::rusqlite::{params, params_from_iter};
use serde::Serialize;

use crate::core::{Core, CREATOR_COLS};
use crate::error::{Error, Result};
use crate::sites::{Creator, CreatorQuery, Page, Post, PostQuery, SiteId, TagCount};

/// A creator across sites: the copy to open, with the merged figures.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergedCreator {
    /// The copy the entry opens, with the newest picture of all copies, the
    /// latest update, the favorites of all sites added up and the highest
    /// post count.
    #[serde(flatten)]
    pub creator: Creator,
    /// Every copy (the opened one included), most recently updated first.
    pub copies: Vec<Creator>,
}

/// A post across sites: the copy to open, and the other sites that have it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergedPost {
    #[serde(flatten)]
    pub post: Post,
    /// The other sites with the same post.
    pub also_on: Vec<SiteId>,
}

/// Where each site's feed is up to; sites missing from it have no more.
pub type FeedCursor = HashMap<SiteId, i64>;

/// The page size every site pages creator posts in.
const PAGE_STEP: i64 = 50;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergedPostPage {
    pub items: Vec<MergedPost>,
    /// For the next page; None at the end.
    pub cursor: Option<FeedCursor>,
    /// Sites that failed this time (they're tried again on the next page).
    pub errors: Vec<String>,
}

/// One grouped search, kept for paging.
struct Grouped {
    key: String,
    made: Instant,
    /// Rowids of each group's matching copies, in the search's order.
    groups: Arc<Vec<Vec<i64>>>,
}

/// A grouped search is used for at most this long.
const KEEP_GROUPED: Duration = Duration::from_secs(600);

fn grouped_cache() -> &'static Mutex<Option<Grouped>> {
    static CACHE: OnceLock<Mutex<Option<Grouped>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// The creator's identity across sites, as SQL over `creators c`: the
/// Kemono/Coomer ID, which Pawchive shares; cum.st's own ID only for a
/// cum.st creator with no match found.
const GROUP_KEY: &str = "CASE c.site
     WHEN 'cumst' THEN COALESCE(
       (SELECT l.other_id FROM creator_links l
         WHERE l.site = 'cumst' AND l.service = c.service AND l.creator_id = c.id
           AND l.other_id IS NOT NULL AND l.other_site != 'cumst'
         ORDER BY l.other_site = 'pawchive' LIMIT 1),
       'cumst#' || c.id)
     WHEN 'pawchive' THEN COALESCE(
       (SELECT l.other_id FROM creator_links l
         WHERE l.site = 'pawchive' AND l.service = c.service AND l.creator_id = c.id
           AND l.other_site = 'kemono' AND l.other_id IS NOT NULL LIMIT 1),
       c.id)
     ELSE c.id END";

/// Which copy an entry opens: the most recently updated one, unless another
/// copy has more posts (the newer one hasn't got everything: not fully
/// imported yet, or a lower tier).
pub fn pick_copy(copies: &[Creator]) -> Option<&Creator> {
    let newest = copies.iter().max_by_key(|c| c.updated)?;
    let most = copies.iter().filter_map(|c| c.post_count).max();
    match (newest.post_count, most) {
        (Some(n), Some(m)) if n < m => copies
            .iter()
            .filter(|c| c.post_count == Some(m))
            .max_by_key(|c| c.updated),
        _ => None,
    }
    .or(Some(newest))
}

/// The merged entry for a creator's copies.
pub fn merge_copies(mut copies: Vec<Creator>) -> Option<MergedCreator> {
    copies.sort_by(|a, b| {
        b.updated
            .cmp(&a.updated)
            .then_with(|| site_order(a.site).cmp(&site_order(b.site)))
    });
    let mut creator = pick_copy(&copies)?.clone();
    // Each site shows the creator's current picture as of its last update,
    // so the most recently updated copy has the newest.
    let fresh = &copies[0];
    creator.avatar_url = fresh.avatar_url.clone();
    creator.avatar_thumbhash = fresh.avatar_thumbhash.clone();
    creator.banner_url = fresh.banner_url.clone();
    creator.updated = fresh.updated;
    creator.favorited = copies.iter().map(|c| c.favorited).sum();
    creator.post_count = copies.iter().filter_map(|c| c.post_count).max();
    creator.indexed = copies
        .iter()
        .map(|c| c.indexed)
        .filter(|&t| t > 0)
        .min()
        .unwrap_or(0);
    Some(MergedCreator { creator, copies })
}

fn site_order(s: SiteId) -> usize {
    SiteId::ALL.iter().position(|x| *x == s).unwrap_or(9)
}

/// The date the merged feed orders by: when the post showed up (a mirror's
/// import date can be years after the publish date).
fn feed_date(p: &Post) -> i64 {
    p.added.max(p.published)
}

/// Files the post has, for picking which site's copy to show.
fn file_count(p: &Post) -> i64 {
    p.files.len() as i64 + p.unlisted_files
}

/// The copy has something to show (files, or a cover image).
fn has_media(p: &Post) -> bool {
    file_count(p) > 0 || p.cover_url.is_some()
}

/// Merge the sites' feed pages newest first, noting in `next` where each
/// site is up to.
fn merge_feeds(pages: Vec<(SiteId, i64, Page<Post>)>, next: &mut FeedCursor) -> Vec<MergedPost> {
    // Posts older than the oldest one a site with more pages returned
    // can't be listed yet: that site's next page may have newer ones.
    let floor = pages
        .iter()
        .filter(|(_, _, p)| p.has_more && !p.items.is_empty())
        .map(|(_, _, p)| p.items.iter().map(feed_date).min().unwrap_or(0))
        .max()
        .unwrap_or(i64::MIN);
    let mut taken: Vec<(Post, SiteId)> = Vec::new();
    for (site, offset, page) in pages {
        let mut used = 0;
        for p in &page.items {
            if feed_date(p) < floor {
                break;
            }
            used += 1;
            taken.push((p.clone(), site));
        }
        if used == page.items.len() {
            if page.has_more {
                next.insert(site, page.next_offset.max(offset + used as i64).max(offset + 1));
            }
        } else {
            // Partly listed: the rest comes again next time. (Counted in
            // shown posts; hidden ones before them may show up twice in
            // the fetch, never in the list, which drops repeats.)
            next.insert(site, offset + used as i64);
        }
    }
    taken.sort_by_key(|(p, _)| std::cmp::Reverse(feed_date(p)));
    // The same post on several sites: listed once, the copy with the
    // most files (then the first site in the usual order).
    let mut items: Vec<MergedPost> = Vec::new();
    let mut at: HashMap<(String, String), usize> = HashMap::new();
    for (p, site) in taken {
        let k = (p.service.clone(), p.id.clone());
        match at.get(&k) {
            Some(&i) => {
                let m = &mut items[i];
                if file_count(&p) > file_count(&m.post) {
                    let old = std::mem::replace(&mut m.post, p);
                    m.also_on.push(old.site);
                } else {
                    m.also_on.push(site);
                }
            }
            None => {
                at.insert(k, items.len());
                items.push(MergedPost {
                    post: p,
                    also_on: vec![],
                });
            }
        }
    }
    items
}

// Match the official label, not a guessed slug: mirrors may assign different
// query IDs to the same creator tag.
fn mirror_tag(tags: &[TagCount], label: &str) -> Option<TagCount> {
    tags.iter().find(|t| t.label == label)
        .or_else(|| tags.iter().find(|t| t.label.eq_ignore_ascii_case(label)))
        .cloned()
}

// Only annotate actual matches. A mirror that ignores its filter must not
// turn an unrelated post into a match. These aliases are for the merged view,
// not stored back into the source post.
fn alias_matching_tags(page: &mut Page<Post>, local: &TagCount, selected: &TagCount) {
    for post in &mut page.items {
        if post.tags.iter().any(|t| t.eq_ignore_ascii_case(&local.tag) || t.eq_ignore_ascii_case(&local.label))
            && !post.tags.iter().any(|t| t.eq_ignore_ascii_case(&selected.label))
        {
            post.tags.push(selected.label.clone());
        }
    }
}

/// Merge one creator's post pages from its copies on several sites, newest
/// (published) first. The same post on several sites is listed once: the
/// copy on the first site in `order` (the user's site order) that has
/// files, the others noted in `also_on`.
fn merge_creator_pages(
    pages: Vec<(SiteId, i64, Page<Post>)>,
    order: &[SiteId],
    next: &mut FeedCursor,
) -> Vec<MergedPost> {
    let rank = |s: SiteId| order.iter().position(|o| *o == s).unwrap_or(usize::MAX);
    let floor = pages
        .iter()
        .filter(|(_, _, p)| p.has_more && !p.items.is_empty())
        .map(|(_, _, p)| p.items.iter().map(|x| x.published).min().unwrap_or(0))
        .max()
        .unwrap_or(i64::MIN);
    let mut taken: Vec<(Post, SiteId)> = Vec::new();
    for (site, offset, page) in pages {
        let mut used = 0;
        for p in &page.items {
            if p.published < floor {
                break;
            }
            used += 1;
            taken.push((p.clone(), site));
        }
        if used == page.items.len() {
            if page.has_more {
                next.insert(site, page.next_offset.max(offset + used as i64).max(offset + 1));
            }
        } else {
            next.insert(site, offset + used as i64);
        }
    }
    taken.sort_by(|(a, sa), (b, sb)| b.published.cmp(&a.published).then(rank(*sa).cmp(&rank(*sb))));
    let mut items: Vec<MergedPost> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for (p, site) in taken {
        match at.get(&p.id) {
            Some(&i) => {
                let m = &mut items[i];
                // A copy with files beats one without (a site that didn't
                // get the files lists the post as text only); then the
                // site order.
                let better = match (has_media(&p), has_media(&m.post)) {
                    (true, false) => true,
                    (false, true) => false,
                    _ => rank(site) < rank(m.post.site),
                };
                let other_tags = if better {
                    let old = std::mem::replace(&mut m.post, p);
                    m.also_on.push(old.site);
                    old.tags
                } else {
                    if !m.also_on.contains(&site) && m.post.site != site {
                        m.also_on.push(site);
                    }
                    p.tags
                };
                for tag in other_tags {
                    if !m.post.tags.iter().any(|t| t.eq_ignore_ascii_case(&tag)) {
                        m.post.tags.push(tag);
                    }
                }
            }
            None => {
                at.insert(p.id.clone(), items.len());
                items.push(MergedPost { post: p, also_on: vec![] });
            }
        }
    }
    items
}

/// One site's copy of a post, for the post page's row of sites.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PostCopy {
    pub site: SiteId,
    pub creator_id: String,
}

/// A post as all of the creator's sites have it: the text of the copy
/// updated last, the files of all of them (each once, the copy on the first
/// site in the user's order kept, so its file loads first).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergedPostDetail {
    #[serde(flatten)]
    pub post: Post,
    /// The sites that have the post, in the user's order.
    pub copies: Vec<PostCopy>,
    /// The site whose title and text were picked first.
    pub text_from: SiteId,
    /// Other descriptions in full/newest order. Only the client can tell
    /// whether a description is still visible after HTML sanitization.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub description_alternatives: Vec<PostDescription>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PostDescription {
    site: SiteId,
    creator_id: String,
    text: String,
    html: Option<String>,
}

/// A picture known only by its hash (no file name of its own): how Kemono
/// and Coomer list images placed in the post text.
pub(crate) fn hash_named(f: &crate::sites::MediaFile) -> bool {
    let stem = f.name.split('.').next().unwrap_or("");
    f.kind == crate::sites::MediaKind::Image
        && stem.len() == 64
        && stem.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Pictures one copy has only in its text that another copy lists as real,
/// named files. The site may keep a different encoding of the same picture
/// (another hash), so they can't be matched by hash: a copy's hash-named
/// pictures are taken as the other copy's when that copy has at least as
/// many named pictures more than this one has. Returns their links.
pub(crate) fn text_picture_twins(copies: &[&Post]) -> std::collections::HashSet<String> {
    let named = |p: &Post| p.files.iter().filter(|f|
        f.kind == crate::sites::MediaKind::Image && !hash_named(f) && !p.is_preview_attachment(f)
    ).count();
    let mut out = std::collections::HashSet::new();
    for (i, p) in copies.iter().enumerate() {
        let bare: Vec<&str> = p.files.iter().filter(|f| hash_named(f) && !p.is_preview_attachment(f)).map(|f| f.url.as_str()).collect();
        if bare.is_empty() {
            continue;
        }
        let own = named(p);
        let covered = copies
            .iter()
            .enumerate()
            .any(|(j, o)| j != i && named(o) >= own + bare.len());
        if covered {
            out.extend(bare.into_iter().map(str::to_string));
        }
    }
    out
}

/// Merge the copies of one post (in the user's site order). `frame` is the
/// site the page was opened on: its copy keeps its place (site, creator,
/// neighbours, revisions) when it has the post.
fn merge_post_copies(
    frame: SiteId,
    preferred: Option<SiteId>,
    found: Vec<(SiteId, String, Post)>,
) -> Option<MergedPostDetail> {
    let fi = found.iter().position(|(s, _, _)| *s == frame).unwrap_or(0);
    let rank = |p: &Post| (p.is_detail, p.edited.unwrap_or(p.added));
    let ti = found.iter().position(|(s, _, post)| preferred == Some(*s) && post.is_detail)
        .or_else(|| {
            // Full copies beat teasers. For automatic selection use the source's
            // edit date when present, then archive-added time; order breaks ties.
            found.iter().enumerate()
                .max_by(|(i, a), (j, b)| rank(&a.2).cmp(&rank(&b.2)).then(j.cmp(i)))
                .map(|(i, _)| i)
        })?;
    let mut post = found.get(fi)?.2.clone();
    let text = &found[ti].2;
    if ti != fi {
        post.title = text.title.clone();
        post.text = text.text.clone();
        post.html = text.html.clone();
        post.edited = text.edited;
        post.tags = text.tags.clone();
        if text.embed.is_some() {
            post.embed = text.embed.clone();
        }
        post.is_detail |= text.is_detail;
    }
    let mut seen = std::collections::HashSet::new();
    let key_of = |f: &crate::sites::MediaFile| {
        let mut k = vec![f.url.clone()];
        if let Some(h) = &f.sha256 {
            k.push(format!("sha:{}", h.to_ascii_lowercase()));
        }
        if let Some(n) = f.size.filter(|n| *n > 0) {
            k.push(format!("name:{}|{n}", f.name.to_lowercase()));
        }
        k
    };
    let twins = text_picture_twins(&found.iter().map(|(_, _, p)| p).collect::<Vec<_>>());
    let mut files = Vec::new();
    // File names of the copies before, counted: the same post with a file
    // of the same name on two sites is one file (one site may keep it
    // smaller). Each earlier file stands for one later file of its name,
    // so posts of "image.png"s keep as many as the fullest copy has.
    let mut names_before: std::collections::HashMap<String, usize> = Default::default();
    // Preserve configured mirror order among full sources, but no preview
    // can hide another source's same-named full file.
    let mut full_names = std::collections::HashSet::new();
    for preview in [false, true] {
        for (_, _, p) in &found {
            let mut names = Vec::new();
            for f in p.files.iter().filter(|f| p.is_preview_attachment(f) == preview) {
                let keys = key_of(f);
                let name = f.name.trim().to_lowercase();
                if preview && full_names.contains(&name) { continue; }
                let left = names_before.get_mut(&name).filter(|n| **n > 0);
                let same = twins.contains(&f.url) || keys.iter().any(|k| seen.contains(k));
                if same || left.is_some() {
                    if !preview {
                        if let Some(n) = left { *n -= 1; }
                    }
                    continue;
                }
                seen.extend(keys);
                if !preview { full_names.insert(name.clone()); }
                names.push(name);
                let mut f = f.clone();
                f.preview_only = preview;
                files.push(f);
            }
            for n in names {
                *names_before.entry(n).or_insert(0) += 1;
            }
        }
    }
    for (_, _, p) in &found {
        for pw in &p.passwords {
            if !post.passwords.contains(pw) {
                post.passwords.push(pw.clone());
            }
        }
        post.unlisted_files = post.unlisted_files.max(p.unlisted_files);
        if post.cover_url.is_none() {
            post.cover_url = p.cover_url.clone();
        }
        if post.creator_name.is_none() {
            post.creator_name = p.creator_name.clone();
        }
    }
    if files.iter().any(|f| !f.preview_only) { post.preview = None; }
    post.files = files;
    let mut alternatives = found.iter().enumerate().filter(|(i, (_, _, p))| {
        *i != ti && (!p.text.trim().is_empty() || p.html.as_deref().is_some_and(|h| !h.trim().is_empty()))
    }).collect::<Vec<_>>();
    alternatives.sort_by_key(|(_, (_, _, p))| std::cmp::Reverse(rank(p)));
    Some(MergedPostDetail {
        copies: found.iter().map(|(s, c, _)| PostCopy { site: *s, creator_id: c.clone() }).collect(),
        text_from: found[ti].0,
        description_alternatives: alternatives.into_iter().map(|(_, (site, cid, p))| PostDescription {
            site: *site,
            creator_id: cid.clone(),
            text: p.text.clone(),
            html: p.html.clone(),
        }).collect(),
        post,
    })
}

impl Core {
    /// The creator's copies on the enabled sites (linked ones, this one
    /// included), in the user's site order.
    pub fn creator_copies(&self, site: SiteId, service: &str, creator_id: &str) -> Vec<(SiteId, String)> {
        let settings = self.settings();
        let order = settings.ordered_sites();
        let mut g: Vec<(SiteId, String)> = self
            .creator_group(site, service, creator_id)
            .unwrap_or_else(|_| vec![(site, creator_id.to_string())])
            .into_iter()
            .filter(|(s, _)| *s == site || (settings.site_enabled(*s) && s.services().contains(&service)))
            .collect();
        g.sort_by_key(|(s, _)| order.iter().position(|o| o == s));
        g.dedup_by_key(|(s, _)| *s);
        // The creator's preferred site goes first.
        if let Some(p) = self.preferred_site(site, service, creator_id) {
            if let Some(i) = g.iter().position(|(s, _)| *s == p) {
                let x = g.remove(i);
                g.insert(0, x);
            }
        }
        g
    }

    /// The site this creator's files should come from first, if one was
    /// chosen (on any linked site).
    pub fn preferred_site(&self, site: SiteId, service: &str, creator_id: &str) -> Option<SiteId> {
        let group = self.creator_group(site, service, creator_id).ok()?;
        let conn = self.db.conn().ok()?;
        for (s, id) in group {
            let p: Option<String> = conn
                .query_row(
                    "SELECT preferred FROM creator_preferred_site WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                    params![s.as_str(), service, id],
                    |r| r.get(0),
                )
                .ok();
            if let Some(p) = p.and_then(|p| SiteId::parse(&p).ok()) {
                return Some(p);
            }
        }
        None
    }

    /// Choose (or with `None`, clear) the creator's preferred site, on each
    /// of its linked sites.
    pub fn set_preferred_site(&self, site: SiteId, service: &str, creator_id: &str, preferred: Option<SiteId>) -> Result<()> {
        let group = self.creator_group(site, service, creator_id)?;
        let conn = self.db.conn()?;
        for (s, id) in group {
            match preferred {
                Some(p) => conn.execute(
                    "INSERT INTO creator_preferred_site (site, service, creator_id, preferred) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(site, service, creator_id) DO UPDATE SET preferred = excluded.preferred",
                    params![s.as_str(), service, id, p.as_str()],
                )?,
                None => conn.execute(
                    "DELETE FROM creator_preferred_site WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                    params![s.as_str(), service, id],
                )?,
            };
        }
        Ok(())
    }

    /// One creator's posts from all of its copies, merged: each post once,
    /// from the first site in the user's order that has it.
    pub async fn merged_creator_posts(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        q: &PostQuery,
        cursor: Option<FeedCursor>,
    ) -> Result<MergedPostPage> {
        let copies = self.creator_copies(site, service, creator_id);
        let order: Vec<SiteId> = copies.iter().map(|(s, _)| *s).collect();
        let cursor = cursor.unwrap_or_else(|| copies.iter().map(|(s, _)| (*s, 0)).collect());
        let selected = if let Some(tag) = q.tag.as_deref().filter(|t| !t.trim().is_empty()) {
            let tags = self.creator_tags(site, service, creator_id).await?;
            Some(tags.iter().find(|t| t.tag.eq_ignore_ascii_case(tag)).cloned()
                .or_else(|| mirror_tag(&tags, tag))
                .unwrap_or_else(|| TagCount { tag: tag.into(), label: tag.into(), count: 0 }))
        } else {
            None
        };
        let fetches = copies.iter().filter_map(|(s, cid)| {
            let offset = *cursor.get(s)?;
            // Sites only page in whole steps of 50: fetch the page the
            // offset falls in and drop the posts already listed.
            let skip = offset.rem_euclid(PAGE_STEP);
            let mut sq = q.clone();
            sq.offset = offset - skip;
            sq.dms = false;
            // Site-only filters don't mean anything on other sites.
            if *s != SiteId::Cumst {
                sq.media_type = None;
            }
            let (s, cid) = (*s, cid.clone());
            let selected = selected.as_ref();
            Some(async move {
                let r: Result<Option<Page<Post>>> = async {
                    let local = if let Some(selected) = selected {
                        let local = if s == site {
                            selected.clone()
                        } else {
                            let tags = self.creator_tags(s, service, &cid).await?;
                            let Some(local) = mirror_tag(&tags, &selected.label) else {
                                return Ok(None);
                            };
                            local
                        };
                        sq.tag = Some(local.tag.clone());
                        Some(local)
                    } else {
                        None
                    };
                    let mut page = self.creator_posts(s, service, &cid, &sq, Some(Duration::from_secs(120))).await?;
                    page.items.drain(..(skip as usize).min(page.items.len()));
                    if let (Some(local), Some(selected)) = (local.as_ref(), selected) {
                        alias_matching_tags(&mut page, local, selected);
                    }
                    Ok(Some(page))
                }.await;
                (s, offset, r)
            })
        });
        let results = futures_util::future::join_all(fetches).await;
        let mut errors = Vec::new();
        let mut next: FeedCursor = HashMap::new();
        let mut pages = Vec::new();
        for (s, offset, r) in results {
            match r {
                Ok(Some(p)) => pages.push((s, offset, p)),
                Ok(None) => {},
                Err(e) => {
                    errors.push(format!("{}: {e}", s.label()));
                    // The site whose page this is fails loudly; the others
                    // are tried again on the next page.
                    if s == site && pages.is_empty() && copies.len() == 1 {
                        return Err(e);
                    }
                    next.insert(s, offset);
                }
            }
        }
        let items = merge_creator_pages(pages, &order, &mut next);
        Ok(MergedPostPage {
            items,
            cursor: (!next.is_empty()).then_some(next),
            errors,
        })
    }

    /// A post as all of the creator's sites have it (see
    /// `MergedPostDetail`). Sites without the post are left out; it fails
    /// only when none has it.
    pub async fn merged_post(
        self: &Arc<Self>,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
        force: bool,
    ) -> Result<MergedPostDetail> {
        let copies = self.creator_copies(site, service, creator_id);
        // Stored copies are used where there are some (`force`: every site
        // is asked); the other sites' copies may come from a followed
        // creator's stored post list too.
        let fetches = copies.iter().map(|(s, cid)| async move {
            let r = self
                .post_cached_first(*s, service, cid, post_id, *s != site, force)
                .await;
            (*s, cid.clone(), r)
        });
        let mut found = Vec::new();
        let mut first_err = None;
        for (s, cid, r) in futures_util::future::join_all(fetches).await {
            match r {
                Ok(p) => found.push((s, cid, p)),
                Err(e) => {
                    if s == site || first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        // Concurrent mirror reads can discover preview evidence after another
        // copy finished loading. Classify all copies against the latest facts.
        for (_, _, p) in &mut found {
            self.classify_preview_copy(p)?;
        }
        let preferred = self.preferred_site(site, service, creator_id);
        let Some(mut m) = merge_post_copies(site, preferred, found) else {
            return Err(first_err.unwrap_or_else(|| crate::error::Error::NotFound));
        };
        // Rules apply to the files of all the copies together.
        m.post.skipped = self.skip_list(&m.post);
        m.post.versions = self.file_rules_of(&m.post).pairs;
        // Worked out for the merged files (each copy keeps its own stored).
        let (lines, _) = self.lines_for(m.post.site, &m.post.service, &m.post.creator_id);
        m.post.auto_tags = Some(crate::autotags::tag_post(&lines, &m.post, None)).filter(|t| !t.is_empty());
        Ok(m)
    }

    /// Download a post from every site that has it, in the user's order:
    /// a file already queued or saved through an earlier site is left to it,
    /// so each file comes once, from the first site that has it.
    pub async fn download_merged_post(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
        extract_archives: bool,
    ) -> Result<usize> {
        let mut total = 0;
        let mut any = false;
        let mut first_err = None;
        let mut posts = Vec::new();
        for (s, cid) in self.creator_copies(site, service, creator_id) {
            match self.post(s, service, &cid, post_id).await {
                Ok(p) => posts.push((s, cid, p)),
                Err(e) => {
                    if s == site || first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        for (_, _, p) in &mut posts {
            self.classify_preview_copy(p)?;
        }
        // Pictures another copy has as named files come from that copy.
        let twins = text_picture_twins(&posts.iter().map(|(_, _, p)| p).collect::<Vec<_>>());
        for (_, _, p) in posts.iter_mut() {
            p.files.retain(|f| !twins.contains(&f.url));
        }
        // Copies that lack files another has: reported to their site.
        self.report_missing_files(service, &posts.iter().map(|(s, c, p)| (*s, c.clone(), p)).collect::<Vec<_>>());
        // Every full candidate must be in the queue before a preview can run.
        // The downloader holds marked previews while those jobs remain pending.
        let mut deferred = Vec::new();
        let candidates = posts.len() as i64;
        for (position, (s, cid, post)) in posts.into_iter().enumerate() {
            let priority = 10 + candidates - position as i64 - 1;
            let previews: Vec<_> = post.files.iter().filter(|f| post.is_preview_attachment(f))
                .map(|f| f.url.clone()).collect();
            if !previews.is_empty() {
                deferred.push((s, cid.clone(), post.clone(), previews, priority));
            }
            let name = match &post.creator_name {
                Some(n) => n.clone(),
                None => self.creator_name(s, service, &cid).await,
            };
            // Manual single-post downloads jump the queue.
            match self.enqueue_post_mode(&post, &name, priority, None, true, extract_archives) {
                Ok(n) => {
                    any = true;
                    total += n;
                }
                Err(e) => {
                    if s == site || first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        for (s, cid, post, urls, priority) in deferred {
            let name = match &post.creator_name {
                Some(n) => n.clone(),
                None => self.creator_name(s, service, &cid).await,
            };
            match self.enqueue_post_files(&post, &name, priority, Some(&urls)) {
                Ok(n) => { any = true; total += n; }
                Err(e) if first_err.is_none() => first_err = Some(e),
                Err(_) => {}
            }
        }
        match (any, first_err) {
            (false, Some(e)) => Err(e),
            _ => Ok(total),
        }
    }

    /// One creator's downloaded posts from all of its copies, newest first,
    /// each post once (the copy on the first site in the user's order).
    pub fn merged_library_posts(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        offset: i64,
        limit: i64,
    ) -> Result<Page<crate::core::LibraryPost>> {
        let mut all: Vec<crate::core::LibraryPost> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (s, cid) in self.creator_copies(site, service, creator_id) {
            let page = self.library_posts_filtered(Some(s), Some((service, &cid)), "", "published", 0, i64::MAX)?;
            for lp in page.items {
                if seen.insert(lp.post.id.clone()) {
                    all.push(lp);
                }
            }
        }
        all.sort_by(|a, b| b.post.published.cmp(&a.post.published).then(b.last_download.cmp(&a.last_download)));
        let total = all.len() as i64;
        let start = offset.clamp(0, total) as usize;
        let end = (start + limit.max(0) as usize).min(all.len());
        Ok(Page {
            items: all.drain(start..end).collect(),
            offset,
            next_offset: end as i64,
            total: Some(total),
            has_more: (end as i64) < total,
        })
    }

    fn enabled_sites(&self) -> Vec<SiteId> {
        let s = self.settings();
        SiteId::ALL
            .into_iter()
            .filter(|x| s.site_enabled(*x))
            .collect()
    }

    /// Creators of every active site, one entry per creator.
    pub async fn search_all_creators(
        self: &Arc<Self>,
        q: CreatorQuery,
    ) -> Result<Page<MergedCreator>> {
        let sites = self.enabled_sites();
        let term = q.q.as_deref().map(str::trim).unwrap_or("").to_string();
        let service = q.service.clone().filter(|s| !s.is_empty() && s != "all");
        for &site in &sites {
            if site.has_creator_index() {
                self.ensure_index(site).await?;
            } else if !term.is_empty() && q.offset == 0 {
                // No list of everyone here: ask the site's own search, and
                // what it finds joins the merged list.
                let live = CreatorQuery {
                    offset: 0,
                    limit: 50,
                    q: Some(term.clone()),
                    service: service.clone(),
                    sort: None,
                };
                if let Err(e) = self.search_creators(site, live).await {
                    log::info!("searching {} for {term}: {e}", site.as_str());
                }
            }
        }
        if sites.is_empty() {
            return Ok(Page {
                items: vec![],
                offset: q.offset,
                next_offset: q.offset,
                total: Some(0),
                has_more: false,
            });
        }
        let core = self.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let groups = core.grouped(&sites, &term, service.as_deref(), q.sort.as_deref())?;
            let limit = if q.limit > 0 { q.limit.min(200) } else { 60 } as usize;
            let start = (q.offset.max(0) as usize).min(groups.len());
            let end = (start + limit).min(groups.len());
            let conn = core.db.conn()?;
            let mut items = Vec::with_capacity(end - start);
            for rowids in &groups[start..end] {
                let copies = core.group_copies(&conn, &sites, rowids)?;
                if let Some(m) = merge_copies(copies) {
                    items.push(m);
                }
            }
            Ok(Page {
                items,
                offset: q.offset,
                next_offset: end as i64,
                total: Some(groups.len() as i64),
                has_more: end < groups.len(),
            })
        }).await.map_err(|e| Error::other(e.to_string()))?
    }

    /// The search's groups in order, from the cache when nothing changed.
    fn grouped(
        self: &Arc<Self>,
        sites: &[SiteId],
        term: &str,
        service: Option<&str>,
        sort: Option<&str>,
    ) -> Result<Arc<Vec<Vec<i64>>>> {
        let conn = self.db.conn()?;
        let settings = self.settings();
        // Excluded: hidden services and blacklisted creators.
        let mut hidden = Vec::new();
        for &site in sites {
            for sv in site.services() {
                if settings.service_hidden(site, sv) {
                    hidden.push(format!(
                        "(c.site = '{}' AND c.service = '{}')",
                        site.as_str(),
                        sv.replace(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_', "")
                    ));
                }
            }
        }
        // Anything that changes the result changes the key.
        let (rows, top, links, black): (i64, i64, i64, i64) = conn.query_row(
            "SELECT (SELECT COUNT(*) FROM creators), (SELECT COALESCE(MAX(rowid), 0) FROM creators),
                    (SELECT COUNT(*) FROM creator_links WHERE other_id IS NOT NULL)
                      + (SELECT COUNT(*) FROM account_groups),
                    (SELECT COUNT(*) FROM blacklist)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let key = format!(
            "{:p}|{sites:?}|{term}|{service:?}|{sort:?}|{}|{rows}|{top}|{links}|{black}|{}",
            Arc::as_ptr(self),
            hidden.join(","),
            crate::accounts::LINKS_EPOCH.load(std::sync::atomic::Ordering::Relaxed)
        );
        {
            let cache = grouped_cache().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(g) = cache.as_ref() {
                if g.key == key && g.made.elapsed() < KEEP_GROUPED {
                    return Ok(g.groups.clone());
                }
            }
        }

        let site_list = sites
            .iter()
            .map(|s| format!("'{}'", s.as_str()))
            .collect::<Vec<_>>()
            .join(",");
        let mut args: Vec<String> = Vec::new();
        let mut filter = String::new();
        if let Some(sv) = service {
            args.push(sv.to_string());
            filter.push_str(&format!(" AND c.service = ?{}", args.len()));
        }
        let term_index = args.len() + 1;
        let rank = if term.is_empty() {
            String::new()
        } else {
            let site_scope = format!("site IN ({site_list})");
            let names = crate::creator_search::name_filter(term, &mut args, &site_scope);
            filter.push_str(&format!(" AND {names}"));
            format!("MAX(lower(c.name) = lower(?{term_index})) DESC, ")
        };
        if !hidden.is_empty() {
            filter.push_str(&format!(" AND NOT ({})", hidden.join(" OR ")));
        }
        let order = match sort {
            Some("updated") => "MAX(c.updated) DESC",
            Some("name") => "MIN(c.name COLLATE NOCASE) ASC",
            Some("indexed") => "MAX(c.indexed) DESC",
            _ => "SUM(c.favorited) DESC",
        };
        let sql = format!(
            "SELECT group_concat(c.rowid) FROM creators c
             WHERE c.site IN ({site_list}){filter}
               AND NOT EXISTS (SELECT 1 FROM blacklist b
                               WHERE b.site = c.site AND b.service = c.service AND b.creator_id = c.id)
             GROUP BY COALESCE(
               (SELECT g.grp FROM account_groups g WHERE g.service = c.service AND g.creator_id = {GROUP_KEY}),
               c.service || ':' || {GROUP_KEY})
             ORDER BY {rank}{order}, MIN(c.rowid)"
        );
        let mut st = conn.prepare(&sql)?;
        let groups: Vec<Vec<i64>> = st
            .query_map(params_from_iter(args.iter()), |r| r.get::<_, String>(0))?
            .filter_map(|r| r.ok())
            .map(|s| s.split(',').filter_map(|n| n.parse().ok()).collect())
            .collect();
        let groups = Arc::new(groups);
        *grouped_cache().lock().unwrap_or_else(|e| e.into_inner()) = Some(Grouped {
            key,
            made: Instant::now(),
            groups: groups.clone(),
        });
        Ok(groups)
    }

    /// All copies of the creator that `rowids` (the copies a search matched)
    /// belong to, on the active sites: a search may match the name one
    /// site uses and not another's.
    fn group_copies(
        &self,
        conn: &crate::db::Conn,
        sites: &[SiteId],
        rowids: &[i64],
    ) -> Result<Vec<Creator>> {
        let Some(&first) = rowids.first() else {
            return Ok(vec![]);
        };
        let (service, key): (String, String) = conn.query_row(
            &format!("SELECT c.service, {GROUP_KEY} FROM creators c WHERE c.rowid = ?1"),
            [first],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        // A creator with linked accounts (other platforms) is one entry
        // with all of them.
        let mut accounts: Vec<(String, String)> = {
            let mut st = conn.prepare_cached(
                "SELECT service, creator_id FROM account_groups WHERE grp =
                   (SELECT grp FROM account_groups WHERE service = ?1 AND creator_id = ?2)",
            )?;
            let rows = st
                .query_map([&service, &key], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            rows
        };
        if accounts.is_empty() {
            accounts.push((service.clone(), key.clone()));
        }
        // The matched account first, so it's the one opened when it can be.
        accounts.sort_by_key(|(s, k)| (s, k) != (&service, &key));
        let mut copies = Vec::new();
        for (service, key) in accounts {
            copies.extend(self.account_copies(conn, sites, &service, &key)?);
        }
        Ok(copies)
    }

    /// One account's copies on the active sites (`key`: the platform id, or
    /// "cumst#<id>" for a cum.st creator not matched to one).
    fn account_copies(
        &self,
        conn: &crate::db::Conn,
        sites: &[SiteId],
        service: &str,
        key: &str,
    ) -> Result<Vec<Creator>> {
        let sql = format!(
            "SELECT {CREATOR_COLS} FROM creators c
             WHERE c.rowid IN (
                 SELECT rowid FROM creators WHERE service = ?1 AND id = ?2 AND site != 'cumst'
                 UNION SELECT c2.rowid FROM creators c2 JOIN creator_links l
                   ON l.site = c2.site AND l.service = c2.service AND l.creator_id = c2.id
                   WHERE c2.service = ?1 AND l.other_id = ?2 AND c2.site IN ('cumst', 'pawchive')
                 UNION SELECT rowid FROM creators WHERE site = 'cumst' AND service = ?1
                   AND 'cumst#' || id = ?2)
               AND {GROUP_KEY} = ?2"
        );
        let mut st = conn.prepare_cached(&sql)?;
        let copies = st
            .query_map([&service, &key], |r| self.row_to_creator(r))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let settings = self.settings();
        Ok(copies
            .into_iter()
            .filter(|c| {
                sites.contains(&c.site)
                    && !settings.service_hidden(c.site, &c.service)
                    && !self.is_blacklisted(c.site, &c.service, &c.id)
            })
            .collect())
    }

    /// The post feeds of every active site, merged newest first.
    pub async fn all_posts(
        self: &Arc<Self>,
        q: &PostQuery,
        cursor: Option<FeedCursor>,
    ) -> Result<MergedPostPage> {
        let tag = q.tag.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let cursor = cursor.unwrap_or_else(|| {
            self.enabled_sites()
                .into_iter()
                // A tag only narrows sites that have tag feeds.
                .filter(|s| tag.is_none() || s.has_tag_feed())
                .map(|s| (s, 0))
                .collect()
        });
        let mut sites: Vec<(SiteId, i64)> = cursor.into_iter().collect();
        sites.sort_by_key(|(s, _)| site_order(*s));
        let fetches = sites.iter().map(|&(site, offset)| {
            let mut sq = q.clone();
            sq.offset = offset;
            sq.dms = false;
            // Site-only sort orders don't mean anything across sites.
            sq.sort = None;
            async move { (site, offset, self.posts(site, &sq).await) }
        });
        let results = futures_util::future::join_all(fetches).await;

        let mut errors = Vec::new();
        let mut next: FeedCursor = HashMap::new();
        // (site, offset, page) of the sites that answered.
        let mut pages: Vec<(SiteId, i64, Page<Post>)> = Vec::new();
        for (site, offset, r) in results {
            match r {
                Ok(p) => pages.push((site, offset, p)),
                Err(e) => {
                    errors.push(format!("{}: {e}", site.label()));
                    next.insert(site, offset);
                }
            }
        }
        let items = merge_feeds(pages, &mut next);
        Ok(MergedPostPage {
            items,
            cursor: (!next.is_empty()).then_some(next),
            errors,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(site: SiteId, updated: i64, posts: Option<i64>) -> Creator {
        Creator {
            site,
            service: "patreon".into(),
            id: "1".into(),
            name: site.as_str().to_string(),
            display_name: None,
            avatar_url: Some(format!("{}-avatar", site.as_str())),
            banner_url: None,
            avatar_thumbhash: None,
            indexed: 5,
            updated,
            favorited: 10,
            post_count: posts,
        }
    }

    #[test]
    fn creators_group_across_sites_and_matches() {
        use crate::db::Db;
        use crate::http::Http;
        use crate::settings::Settings;
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db.clone(),
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        ));
        let mk = |site, id: &str, name: &str, updated| Creator {
            id: id.into(),
            name: name.into(),
            ..c(site, updated, None)
        };
        core.upsert_creators(&[
            mk(SiteId::Kemono, "1", "Alice", 100),
            mk(SiteId::Pawchive, "1", "alice_old", 300),
            mk(SiteId::Cumst, "900", "AliceCS", 200),
            mk(SiteId::Cumst, "901", "Carol", 50),
            mk(SiteId::Kemono, "2", "Bob", 10),
        ])
        .unwrap();
        db.conn()
            .unwrap()
            .execute(
                "INSERT INTO creator_links (site, service, creator_id, other_site, other_id, checked_at)
                 VALUES ('cumst', 'patreon', '900', 'kemono', '1', 1)",
                [],
            )
            .unwrap();
        let sites = SiteId::ALL.to_vec();
        let conn = db.conn().unwrap();
        let names = |term: &str| -> Vec<Vec<String>> {
            core.grouped(&sites, term, None, Some("updated"))
                .unwrap()
                .iter()
                .map(|g| {
                    let mut v: Vec<String> = core
                        .group_copies(&conn, &sites, g)
                        .unwrap()
                        .into_iter()
                        .map(|c| format!("{}:{}", c.site.as_str(), c.id))
                        .collect();
                    v.sort();
                    v
                })
                .collect()
        };
        assert_eq!(
            names(""),
            vec![
                vec!["cumst:900", "kemono:1", "pawchive:1"],
                vec!["cumst:901"],
                vec!["kemono:2"],
            ]
        );
        // Matching one copy's name brings the creator's other copies.
        assert_eq!(
            names("AliceCS"),
            vec![vec!["cumst:900", "kemono:1", "pawchive:1"]]
        );
        assert_eq!(names("Bo"), vec![vec!["kemono:2"]]);
        let m = merge_copies(
            core.group_copies(
                &conn,
                &sites,
                &core.grouped(&sites, "Alice", None, None).unwrap()[0],
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(m.creator.site, SiteId::Pawchive);
        assert_eq!(m.copies.len(), 3);
    }

    #[test]
    fn marked_preview_cannot_hide_a_full_copy_even_when_ranked_first() {
        let mut low = post(SiteId::Cumst, "9", 200, 1);
        low.files[0].name = "page.png".into();
        low.files[0].url = "https://preview.example/page.png".into();
        low.files[0].preview_only = true;
        low.files[0].sha256 = Some("a".repeat(64));
        let mut high = post(SiteId::Pawchive, "9", 100, 1);
        high.files[0].name = "page.png".into();
        high.files[0].url = "https://full.example/page.png".into();
        high.files[0].sha256 = Some("b".repeat(64));
        let merged = merge_post_copies(SiteId::Cumst, Some(SiteId::Cumst), vec![
            (SiteId::Cumst, "a".into(), low), (SiteId::Pawchive, "b".into(), high),
        ]).unwrap();
        assert_eq!(merged.post.files.len(), 1);
        assert_eq!(merged.post.files[0].url, "https://full.example/page.png");
        assert!(!merged.post.files[0].preview_only);
    }

    #[test]
    fn post_copies_merge_files_and_take_the_newest_text() {
        let f = |url: &str, sha: Option<&str>| {
            let mut x = post(SiteId::Kemono, "1", 0, 1).files.remove(0);
            x.url = url.into();
            x.sha256 = sha.map(Into::into);
            x
        };
        let mut cum = post(SiteId::Cumst, "9", 100, 0);
        cum.title = "old".into();
        cum.files = vec![f("https://cum/a", Some("AA")), f("https://mega.nz/x", None)];
        let mut paw = post(SiteId::Pawchive, "9", 500, 0);
        paw.title = "new".into();
        paw.passwords = vec!["pw".into()];
        paw.files = vec![
            f("https://paw/a", Some("aa")),
            f("https://mega.nz/x", None),
            f("https://paw/b", Some("bb")),
        ];
        let m = merge_post_copies(
            SiteId::Cumst,
            None,
            vec![(SiteId::Cumst, "c".into(), cum), (SiteId::Pawchive, "p".into(), paw)],
        )
        .unwrap();
        // The page's own copy keeps its place; the newer copy's text shows.
        assert_eq!(m.post.site, SiteId::Cumst);
        assert_eq!(m.post.title, "new");
        assert_eq!(m.text_from, SiteId::Pawchive);
        assert_eq!(m.post.passwords, vec!["pw".to_string()]);
        // Same hash or same link: once, from the first site in order.
        let urls: Vec<&str> = m.post.files.iter().map(|f| f.url.as_str()).collect();
        assert_eq!(urls, vec!["https://cum/a", "https://mega.nz/x", "https://paw/b"]);
        assert_eq!(m.copies.len(), 2);
    }

    #[test]
    fn alternative_descriptions_keep_the_preferred_title_and_follow_mirror_rank() {
        let mut preferred = post(SiteId::Cumst, "9", 100, 0);
        preferred.is_detail = true;
        preferred.title = "Preferred title".into();
        preferred.html = Some("<p><br></p>".into());
        let mut older = post(SiteId::Kemono, "9", 150, 0);
        older.is_detail = true;
        older.text = "Older full description".into();
        let mut newer = post(SiteId::Pawchive, "9", 250, 0);
        newer.is_detail = true;
        newer.html = Some("<img src='/post.png'>".into());
        let detail = merge_post_copies(SiteId::Cumst, Some(SiteId::Cumst), vec![
            (preferred.site, "a".into(), preferred),
            (older.site, "b".into(), older),
            (newer.site, "c".into(), newer),
        ]).unwrap();
        assert_eq!(detail.post.title, "Preferred title");
        assert_eq!(detail.text_from, SiteId::Cumst);
        assert_eq!(detail.description_alternatives.iter().map(|p| p.site).collect::<Vec<_>>(),
            [SiteId::Pawchive, SiteId::Kemono]);
        assert_eq!(detail.description_alternatives[0].creator_id, "c");
    }

    #[test]
    fn current_edit_date_wins_in_auto_but_a_full_preferred_copy_can_override() {
        let mut kem = post(SiteId::Kemono, "9", 250, 0);
        kem.is_detail = true;
        let mut paw = post(SiteId::Pawchive, "9", 100, 0);
        paw.is_detail = true;
        paw.edited = Some(390);
        let merge = |kem: &Post, preferred| {
            merge_post_copies(
                SiteId::Kemono,
                preferred,
                vec![(kem.site, "k".into(), kem.clone()), (paw.site, "p".into(), paw.clone())],
            ).unwrap()
        };
        let auto = merge(&kem, None);
        assert_eq!(auto.text_from, SiteId::Pawchive);
        assert_eq!(auto.post.edited, Some(390));
        let pinned = merge(&kem, Some(SiteId::Kemono));
        assert_eq!(pinned.text_from, SiteId::Kemono);
        assert_eq!(pinned.post.edited, None);
        kem.is_detail = false;
        kem.edited = Some(999);
        assert_eq!(merge(&kem, Some(SiteId::Kemono)).text_from, SiteId::Pawchive);
    }

    #[test]
    fn text_pictures_give_way_to_named_files() {
        let pic = |url: &str, name: &str| {
            let mut x = post(SiteId::Kemono, "1", 0, 1).files.remove(0);
            x.url = url.into();
            x.name = name.into();
            x
        };
        let h = |c: char| format!("{}.jpg", c.to_string().repeat(64));
        let mut kem = post(SiteId::Kemono, "9", 100, 0);
        kem.files = vec![pic("k1", &h('a')), pic("k2", &h('b')), pic("k3", &h('c'))];
        let mut paw = post(SiteId::Pawchive, "9", 100, 0);
        paw.files = vec![pic("p1", "Peach-AB.jpg"), pic("p2", "Peach-CD.jpg"), pic("p3", "Peach-EF.jpg")];
        let m = merge_post_copies(
            SiteId::Kemono,
            None,
            vec![(SiteId::Kemono, "k".into(), kem.clone()), (SiteId::Pawchive, "p".into(), paw.clone())],
        )
        .unwrap();
        let urls: Vec<&str> = m.post.files.iter().map(|f| f.url.as_str()).collect();
        assert_eq!(urls, vec!["p1", "p2", "p3"]);
        // A text picture next to the same named files is a picture of its own.
        kem.files = vec![pic("k1", &h('a')), pic("p1", "Peach-AB.jpg"), pic("p2", "Peach-CD.jpg"), pic("p3", "Peach-EF.jpg")];
        assert!(text_picture_twins(&[&kem, &paw]).is_empty());
        // The same name in two copies of the post: one file, from the first.
        let mut cum = post(SiteId::Cumst, "9", 100, 0);
        cum.files = vec![pic("c1", "Chloe-29.png"), pic("c2", "extra.png")];
        paw.files = vec![pic("p1", "chloe-29.PNG")];
        let m = merge_post_copies(
            SiteId::Cumst,
            None,
            vec![(SiteId::Pawchive, "p".into(), paw), (SiteId::Cumst, "c".into(), cum)],
        )
        .unwrap();
        let urls: Vec<&str> = m.post.files.iter().map(|f| f.url.as_str()).collect();
        assert_eq!(urls, vec!["p1", "c2"]);
    }

    fn post(site: SiteId, id: &str, added: i64, files: usize) -> Post {
        let file = crate::sites::MediaFile {
            url: format!("https://x/{id}"),
            preview_only: false,
            alternates: vec![],
            name: "a.jpg".into(),
            kind: crate::sites::MediaKind::Image,
            thumb_url: None,
            thumbhash: None,
            sha256: None,
            md5: None,
            uploaded: None,
            size: None,
            width: None,
            height: None,
            duration_ms: None,
        };
        Post {
            site,
            service: "patreon".into(),
            creator_id: "1".into(),
            creator_name: None,
            id: id.into(),
            title: id.into(),
            text: String::new(),
            html: None,
            published: 0,
            added,
            edited: None,
            files: vec![file; files],
            tags: vec![],
            is_detail: false,
            prev_id: None,
            next_id: None,
            cover_url: None,
            unlisted_files: 0,
            links: vec![],
            passwords: vec![],
            skipped: vec![],
            versions: Vec::new(),
            auto_tags: None,
            embed: None,
            revisions: vec![],
            preview: None,
        }
    }

    fn page(items: Vec<Post>, offset: i64, has_more: bool) -> Page<Post> {
        Page {
            next_offset: offset + items.len() as i64,
            items,
            offset,
            total: None,
            has_more,
        }
    }

    #[test]
    fn creator_tag_mapping_uses_official_mirror_ids_and_only_aliases_matches() {
        let paw = TagCount { tag: "Example Tag".into(), label: "Example Tag".into(), count: 36 };
        let cum = TagCount { tag: "example-tag".into(), label: "Example Tag".into(), count: 51 };
        let other = TagCount { tag: "example-tag-2".into(), label: "Example Tag 2".into(), count: 11 };
        assert_eq!(mirror_tag(&[other.clone(), cum.clone()], &paw.label).unwrap().tag, "example-tag");
        assert_eq!(mirror_tag(&[paw.clone()], &cum.label).unwrap().tag, "Example Tag");
        assert!(mirror_tag(&[other.clone()], &paw.label).is_none());
        let mut matching = post(SiteId::Cumst, "1", 0, 1);
        matching.tags = vec![cum.tag.clone()];
        let mut unrelated = post(SiteId::Cumst, "2", 0, 1);
        unrelated.tags = vec![other.tag];
        let mut p = page(vec![matching, unrelated], 0, true);
        alias_matching_tags(&mut p, &cum, &paw);
        assert_eq!(p.items[0].tags, vec!["example-tag", "Example Tag"]);
        assert_eq!(p.items[1].tags, vec!["example-tag-2"]);
        assert_eq!(p.next_offset, 2);
        assert!(p.has_more);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn merged_creator_tag_queries_use_each_mirrors_id() {
        use crate::{db::Db, http::Http, settings::{Settings, SiteLimits}};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let requests = seen.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0; 4096];
                let n = socket.read(&mut buf).await.unwrap();
                let path = String::from_utf8_lossy(&buf[..n]).split_whitespace().nth(1).unwrap().to_owned();
                requests.lock().unwrap().push(path.clone());
                let body = if path.contains("/user/paw/") {
                    if path.ends_with("/tags") {
                        serde_json::json!([{"tag":"Example Tag","post_count":1}])
                    } else {
                        serde_json::json!([{"id":"1","user":"paw","service":"patreon","published":3,"tags":["Example Tag"]}])
                    }
                } else if path.ends_with("/tags") {
                    serde_json::json!({"tags":[{"slug":"example-tag","label":"Example Tag","count":1}]})
                } else {
                    serde_json::json!({"total":2,"posts":[
                        {"id":"2","creatorId":"cum","service":"patreon","published":2,"tags":["example-tag"]},
                        {"id":"3","creatorId":"cum","service":"patreon","published":1,"tags":["example-tag-2"]}
                    ]})
                }.to_string();
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            }
        });
        let temp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&temp.path().join("test.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let mut settings = Settings::default();
        for site in [SiteId::Pawchive, SiteId::Cumst] {
            settings.base_urls.insert(site.as_str().into(), base.clone());
            settings.site_limits.insert(site.as_str().into(), SiteLimits { max_files: 1, file_gap_ms: 50, api_gap_ms: 50 });
        }
        settings.disabled_sites.retain(|s| s != "pawchive" && s != "cumst");
        http.apply_settings(&settings);
        let core = Core::new(app.handle().clone(), db.clone(), http, settings, crate::storage::Dirs::for_test(temp.path()));
        db.conn().unwrap().execute("INSERT INTO creator_links (site,service,creator_id,other_site,other_id,checked_at) VALUES
            ('pawchive','patreon','paw','cumst','cum',0),('cumst','patreon','cum','pawchive','paw',0)", []).unwrap();
        for (site, id, tag) in [(SiteId::Pawchive, "paw", "Example Tag"), (SiteId::Cumst, "cum", "example-tag")] {
            let q = PostQuery { tag: Some(tag.into()), ..Default::default() };
            let result = core.merged_creator_posts(site, "patreon", id, &q, None).await.unwrap();
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            let ids: Vec<_> = result.items.iter().filter(|p| p.post.tags.iter().any(|t| t == "Example Tag")).map(|p| p.post.id.as_str()).collect();
            assert_eq!(ids, vec!["1", "2"]);
        }
        let paths = seen.lock().unwrap();
        assert!(paths.iter().any(|p| p.contains("/user/paw/posts?o=0&tag=Example%20Tag")), "{paths:?}");
        assert!(paths.iter().any(|p| p.contains("/user/cum/posts?o=0&n=50&tag=example-tag")), "{paths:?}");
        assert!(paths.iter().filter(|p| p.contains("/posts?")).all(|p| p.ends_with("tag=Example%20Tag") || p.ends_with("tag=example-tag")), "{paths:?}");
        server.abort();
    }

    #[test]
    fn creator_copies_merge_by_site_order() {
        let mut a = post(SiteId::Cumst, "1", 300, 2);
        a.published = 300;
        a.tags = vec!["Matching tag".into()];
        let mut b = post(SiteId::Pawchive, "1", 900, 5);
        b.published = 300;
        b.tags = vec!["Preferred tag".into()];
        let mut c = post(SiteId::Pawchive, "2", 100, 1);
        c.published = 200;
        let mut d = post(SiteId::Cumst, "3", 100, 1);
        d.published = 100;
        let order = [SiteId::Pawchive, SiteId::Cumst];
        let mut next = HashMap::new();
        let items = merge_creator_pages(
            vec![
                (SiteId::Cumst, 0, page(vec![a, d], 0, true)),
                (SiteId::Pawchive, 0, page(vec![b, c], 0, false)),
            ],
            &order,
            &mut next,
        );
        // Post 1 from Pawchive (first in the order), also on cum.st.
        let got: Vec<(&str, SiteId, Vec<SiteId>)> =
            items.iter().map(|m| (m.post.id.as_str(), m.post.site, m.also_on.clone())).collect();
        assert_eq!(
            got,
            vec![
                ("1", SiteId::Pawchive, vec![SiteId::Cumst]),
                ("2", SiteId::Pawchive, vec![]),
                ("3", SiteId::Cumst, vec![]),
            ]
        );
        assert_eq!(next.get(&SiteId::Cumst), Some(&2));
        assert_eq!(items[0].post.tags, vec!["Preferred tag", "Matching tag"]);
    }

    #[test]
    fn a_copy_with_files_beats_an_empty_one() {
        // cum.st is first in the order but didn't get the files.
        let mut a = post(SiteId::Cumst, "1", 300, 0);
        a.published = 300;
        let mut b = post(SiteId::Pawchive, "1", 300, 4);
        b.published = 300;
        let mut next = HashMap::new();
        let items = merge_creator_pages(
            vec![
                (SiteId::Cumst, 0, page(vec![a], 0, false)),
                (SiteId::Pawchive, 0, page(vec![b], 0, false)),
            ],
            &[SiteId::Cumst, SiteId::Pawchive],
            &mut next,
        );
        assert_eq!(items.len(), 1);
        assert_eq!((items[0].post.site, items[0].also_on.clone()), (SiteId::Pawchive, vec![SiteId::Cumst]));
    }

    #[test]
    fn feeds_merge_newest_first_without_skipping() {
        let mut next = FeedCursor::new();
        let items = merge_feeds(
            vec![
                (
                    SiteId::Kemono,
                    0,
                    page(
                        vec![
                            post(SiteId::Kemono, "a", 90, 1),
                            post(SiteId::Kemono, "b", 50, 1),
                        ],
                        0,
                        true,
                    ),
                ),
                (
                    SiteId::Pawchive,
                    0,
                    page(
                        vec![
                            post(SiteId::Pawchive, "c", 80, 1),
                            post(SiteId::Pawchive, "a", 70, 3),
                            post(SiteId::Pawchive, "d", 40, 1),
                        ],
                        0,
                        true,
                    ),
                ),
                (
                    SiteId::Cumst,
                    0,
                    page(vec![post(SiteId::Cumst, "e", 60, 1)], 0, false),
                ),
            ],
            &mut next,
        );
        // Kemono's page ends at 50, Pawchive's at 40: older than 50 waits.
        let ids: Vec<&str> = items.iter().map(|m| m.post.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "c", "e", "b"]);
        // "a" on both sites: Pawchive's copy has more files.
        assert_eq!(items[0].post.site, SiteId::Pawchive);
        assert_eq!(items[0].also_on, vec![SiteId::Kemono]);
        assert_eq!(next.get(&SiteId::Kemono), Some(&2));
        assert_eq!(next.get(&SiteId::Pawchive), Some(&2));
        assert_eq!(next.get(&SiteId::Cumst), None);
    }

    #[test]
    fn newest_copy_wins_unless_it_has_fewer_posts() {
        let m = merge_copies(vec![
            c(SiteId::Kemono, 100, Some(50)),
            c(SiteId::Pawchive, 200, Some(50)),
        ])
        .unwrap();
        assert_eq!(m.creator.site, SiteId::Pawchive);
        assert_eq!(m.creator.favorited, 20);

        // The newer copy is missing posts: open the fuller one, still with
        // the newest picture.
        let m = merge_copies(vec![
            c(SiteId::Kemono, 100, Some(80)),
            c(SiteId::Pawchive, 200, Some(50)),
        ])
        .unwrap();
        assert_eq!(m.creator.site, SiteId::Kemono);
        assert_eq!(m.creator.avatar_url.as_deref(), Some("pawchive-avatar"));
        assert_eq!(m.creator.updated, 200);
        assert_eq!(m.creator.post_count, Some(80));
        assert_eq!(m.copies[0].site, SiteId::Pawchive);

        // Unknown counts don't override the newest.
        let m = merge_copies(vec![
            c(SiteId::Kemono, 100, None),
            c(SiteId::Pawchive, 200, None),
        ])
        .unwrap();
        assert_eq!(m.creator.site, SiteId::Pawchive);
    }
}
