//! Tag rules: lines that tag posts and files by a word (or regular
//! expression) found in their title, file names, description or the post's
//! own tags. Global lines apply to every creator; a creator's own lines to
//! that creator on every linked site (as file rules do).
//!
//! Only the stored posts are read (nothing is fetched). A match in a file
//! name tags that file; a match anywhere else tags every file of the post.
//! A post tag that a line with "post tags" ticked matches is replaced by the
//! line's tag (it isn't sent to Hydrus itself).
//!
//! The tags of each post are kept with the version of the lines that made
//! them, so a post is looked at again only when the lines change.

use std::collections::{BTreeMap, HashMap};

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::Digest;

use crate::core::Core;
use crate::db::{json_col, now};
use crate::error::{Error, Result};
use crate::filters::{Compiled, FileRule};
use crate::sites::{Post, SiteId};

/// One tag line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct TagLine {
    /// A word or phrase (any case, whole words), or a regular expression.
    pub text: String,
    pub regex: bool,
    /// Where to look.
    pub title: bool,
    pub filename: bool,
    pub description: bool,
    pub tags: bool,
    /// The tag it gives (`character:nami`).
    pub tag: String,
}

/// The tags the lines gave a post.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AutoTags {
    /// Tags for every file of the post.
    pub post: Vec<String>,
    /// Tags for one file only (its name matched), by the file's link.
    pub files: BTreeMap<String, Vec<String>>,
    /// The post's own tags that lines replaced (as the site wrote them).
    pub replaced: Vec<String>,
}

impl AutoTags {
    /// A file's tags: the post's and its own.
    pub fn for_file(&self, url: &str) -> Vec<String> {
        let mut out = self.post.clone();
        for t in self.files.get(url).into_iter().flatten() {
            if !out.contains(t) {
                out.push(t.clone());
            }
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.post.is_empty() && self.files.is_empty() && self.replaced.is_empty()
    }
}

/// A tag as stored and sent: one space between words, lower case,
/// `ns: x` as `ns:x`.
pub fn clean(tag: &str) -> Option<String> {
    let t = tag.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let t = t.trim_start_matches('-').trim().to_string();
    let t = match t.split_once(':') {
        Some((ns, rest)) => format!("{}:{}", ns.trim(), rest.trim()),
        None => t,
    };
    (!t.is_empty() && !t.starts_with(':') && !t.ends_with(':')).then_some(t)
}

fn compile_line(l: &TagLine) -> Result<Compiled> {
    FileRule { text: l.text.clone(), regex: l.regex, ..Default::default() }.compile()
}

/// Lines ready to match: the usable ones, each with its tag.
pub fn compile_lines(lines: &[TagLine]) -> Result<Vec<(Compiled, TagLine, String)>> {
    let mut out = Vec::new();
    for l in lines {
        if l.text.trim().is_empty() {
            continue;
        }
        let Some(tag) = clean(&l.tag) else {
            return Err(Error::other(format!("The line \"{}\" has no tag", l.text.trim())));
        };
        if !(l.title || l.filename || l.description || l.tags) {
            return Err(Error::other(format!("The line \"{}\" looks nowhere", l.text.trim())));
        }
        out.push((compile_line(l)?, l.clone(), tag));
    }
    Ok(out)
}

/// The post's description as plain text.
fn description(p: &Post) -> String {
    match p.html.as_deref().filter(|h| !h.trim().is_empty()) {
        Some(h) => crate::passwords::html_to_text(h),
        None => p.text.clone(),
    }
}

/// What the lines give a post (and its files). `hits` counts, per line,
/// the files it tagged.
pub fn tag_post(lines: &[(Compiled, TagLine, String)], p: &Post, mut hits: Option<&mut Vec<usize>>) -> AutoTags {
    let mut out = AutoTags::default();
    if lines.is_empty() {
        return out;
    }
    // The description is read only when a line looks there.
    let desc = lines.iter().any(|(_, l, _)| l.description).then(|| description(p));
    let add = |list: &mut Vec<String>, t: &str| {
        if !list.iter().any(|x| x == t) {
            list.push(t.to_string());
        }
    };
    for (i, (c, l, tag)) in lines.iter().enumerate() {
        let mut whole = (l.title && c.is_match(&p.title))
            || desc.as_deref().is_some_and(|d| l.description && c.is_match(d));
        if l.tags {
            for t in &p.tags {
                if c.is_match(t) {
                    whole = true;
                    add(&mut out.replaced, t);
                }
            }
        }
        let mut n = 0;
        if whole {
            add(&mut out.post, tag);
            n = p.files.len();
        } else if l.filename {
            for f in &p.files {
                if c.is_match(&f.name) {
                    add(out.files.entry(f.url.clone()).or_default(), tag);
                    n += 1;
                }
            }
        }
        if let Some(h) = hits.as_deref_mut() {
            if let Some(x) = h.get_mut(i) {
                *x += n;
            }
        }
    }
    // A file's own tag the whole post has anyway.
    let post = out.post.clone();
    out.files.retain(|_, v| {
        v.retain(|t| !post.contains(t));
        !v.is_empty()
    });
    out
}

/// A post in the preview: its tags.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagPreviewPost {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub post_id: String,
    pub post_title: String,
    pub published: i64,
    pub tags: AutoTags,
    /// File names by link, for the files that have their own tags.
    pub file_names: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TagPreview {
    /// Per usable line: the files it tags.
    pub line_counts: Vec<usize>,
    pub posts_scanned: usize,
    pub tagged_posts: usize,
    /// The newest tagged posts (up to 200).
    pub posts: Vec<TagPreviewPost>,
}

/// Where global lines are kept (as a creator with no site).
const GLOBAL: (&str, &str, &str) = ("", "", "");

impl Core {
    fn stored_lines(&self, conn: &crate::db::Conn, site: &str, service: &str, creator_id: &str) -> Result<Vec<TagLine>> {
        let s: Option<String> = conn
            .query_row(
                "SELECT lines FROM tag_lines WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                params![site, service, creator_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(s.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
    }

    /// The lines for every creator.
    pub fn global_tag_lines(&self) -> Result<Vec<TagLine>> {
        let (a, b, c) = GLOBAL;
        self.stored_lines(&self.db.conn()?, a, b, c)
    }

    /// The creator's own lines (or those set on a linked site).
    pub fn creator_tag_lines(&self, site: SiteId, service: &str, creator_id: &str) -> Result<Vec<TagLine>> {
        let group = self.creator_group(site, service, creator_id)?;
        let conn = self.db.conn()?;
        for (s, id) in group {
            let lines = self.stored_lines(&conn, s.as_str(), service, &id)?;
            if !lines.is_empty() {
                return Ok(lines);
            }
        }
        Ok(vec![])
    }

    /// The lines for a creator's posts (the creator's first) and their
    /// version.
    pub(crate) fn lines_for(&self, site: SiteId, service: &str, creator_id: &str) -> (Vec<(Compiled, TagLine, String)>, String) {
        let mut all = self.creator_tag_lines(site, service, creator_id).unwrap_or_default();
        all.extend(self.global_tag_lines().unwrap_or_default());
        let version = version_of(&all);
        (compile_lines(&all).unwrap_or_default(), version)
    }

    /// The tags the lines give a post: the stored ones when the lines
    /// haven't changed since, else worked out (and stored).
    pub fn auto_tags(&self, p: &Post) -> AutoTags {
        let (lines, version) = self.lines_for(p.site, &p.service, &p.creator_id);
        let Ok(conn) = self.db.conn() else {
            return tag_post(&lines, p, None);
        };
        let stored: Option<(String, String)> = conn
            .query_row(
                "SELECT version, data FROM post_auto_tags WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                params![p.site.as_str(), p.service, p.creator_id, p.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        let fresh = tag_post(&lines, p, None);
        match stored {
            // The same lines: the post may have more files (links) now.
            Some((v, d)) if v == version && serde_json::from_str::<AutoTags>(&d).ok().as_ref() == Some(&fresh) => fresh,
            _ => {
                let _ = store(&conn, p, &version, &fresh);
                fresh
            }
        }
    }

    /// A post's tags as stored (for Hydrus), worked out from the stored
    /// post when the lines changed since.
    pub fn stored_auto_tags(&self, site: SiteId, service: &str, creator_id: &str, post_id: &str) -> AutoTags {
        let Ok(conn) = self.db.conn() else { return AutoTags::default() };
        let (lines, version) = self.lines_for(site, service, creator_id);
        let stored: Option<(String, String)> = conn
            .query_row(
                "SELECT version, data FROM post_auto_tags WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                params![site.as_str(), service, creator_id, post_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        if let Some((v, d)) = &stored {
            if *v == version {
                return serde_json::from_str(d).unwrap_or_default();
            }
        }
        match Self::cached_post_on(&conn, site, service, creator_id, post_id) {
            Ok(Some(p)) => {
                let p = self.with_cached_extras(&conn, p);
                let t = tag_post(&lines, &p, None);
                let _ = store(&conn, &p, &version, &t);
                t
            }
            _ => AutoTags::default(),
        }
    }

    /// Save the global lines (`None` creator) or a creator's (on each of
    /// its linked sites), then tag the posts they cover again.
    pub fn set_tag_lines(&self, creator: Option<(SiteId, &str, &str)>, lines: &[TagLine]) -> Result<usize> {
        let lines: Vec<TagLine> = lines
            .iter()
            .filter(|l| !l.text.trim().is_empty())
            .map(|l| TagLine { text: l.text.trim().to_string(), tag: clean(&l.tag).unwrap_or_default(), ..l.clone() })
            .collect();
        compile_lines(&lines)?;
        let json = serde_json::to_string(&lines)?;
        let places: Vec<(String, String, String)> = match creator {
            None => vec![(GLOBAL.0.into(), GLOBAL.1.into(), GLOBAL.2.into())],
            Some((site, service, id)) => self
                .creator_group(site, service, id)?
                .into_iter()
                .map(|(s, i)| (s.as_str().to_string(), service.to_string(), i))
                .collect(),
        };
        {
            let conn = self.db.conn()?;
            for (s, sv, id) in &places {
                if lines.is_empty() {
                    conn.execute(
                        "DELETE FROM tag_lines WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                        params![s, sv, id],
                    )?;
                } else {
                    conn.execute(
                        "INSERT INTO tag_lines (site, service, creator_id, lines, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(site, service, creator_id) DO UPDATE SET lines = excluded.lines, updated_at = excluded.updated_at",
                        params![s, sv, id, json, now()],
                    )?;
                }
            }
        }
        let creators: Vec<(SiteId, String, String)> = match creator {
            Some(_) => places
                .into_iter()
                .filter_map(|(s, sv, id)| Some((SiteId::parse(&s).ok()?, sv, id)))
                .collect(),
            None => {
                let conn = self.db.conn()?;
                let mut st = conn.prepare("SELECT DISTINCT site, service, creator_id FROM posts")?;
                let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
                rows.flatten().filter_map(|(s, sv, id)| Some((SiteId::parse(&s).ok()?, sv, id))).collect()
            }
        };
        let mut changed = 0;
        for (s, sv, id) in creators {
            changed += self.retag_creator(s, &sv, &id)?;
        }
        if changed > 0 {
            self.hydrus.push_wake.notify_one();
        }
        Ok(changed)
    }

    /// Tag a creator's stored posts again; files of posts whose tags
    /// changed go to Hydrus again. Returns how many posts changed.
    fn retag_creator(&self, site: SiteId, service: &str, creator_id: &str) -> Result<usize> {
        let (lines, version) = self.lines_for(site, service, creator_id);
        let conn = self.db.conn()?;
        let mut old: HashMap<String, (String, String)> = HashMap::new();
        {
            let mut st = conn.prepare_cached(
                "SELECT post_id, version, data FROM post_auto_tags WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
            )?;
            let rows = st.query_map(params![site.as_str(), service, creator_id], |r| {
                Ok((r.get::<_, String>(0)?, (r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
            })?;
            old.extend(rows.flatten());
        }
        let posts: Vec<Post> = {
            let mut st = conn.prepare_cached("SELECT data FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3")?;
            let rows = st.query_map(params![site.as_str(), service, creator_id], |r| json_col::<Post>(r.get(0)?))?;
            rows.flatten().collect()
        };
        let mut changed = 0;
        for p in posts {
            if old.get(&p.id).is_some_and(|(v, _)| *v == version) {
                continue;
            }
            let p = self.with_cached_extras(&conn, p);
            let t = tag_post(&lines, &p, None);
            let before: AutoTags = old.get(&p.id).and_then(|(_, d)| serde_json::from_str(d).ok()).unwrap_or_default();
            store(&conn, &p, &version, &t)?;
            if before != t {
                changed += 1;
                conn.execute(
                    "UPDATE hydrus_sync SET meta_version = 0 WHERE state = 'done' AND library_id IN
                       (SELECT id FROM library_files WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4)",
                    params![site.as_str(), service, creator_id, p.id],
                )?;
            }
        }
        Ok(changed)
    }

    /// What `lines` (with the global lines after them, unless they are the
    /// global lines) would tag among a creator's stored posts, or among all
    /// stored posts for the global lines. With `only`, the posts listed and
    /// counted are those that line (an index into `lines`) tags.
    pub fn tag_preview(&self, creator: Option<(SiteId, &str, &str)>, lines: &[TagLine], only: Option<usize>) -> Result<TagPreview> {
        let own = compile_lines(lines)?;
        let n_own = own.len();
        let mut all = own;
        let posts = match creator {
            Some((site, service, id)) => {
                all.extend(compile_lines(&self.global_tag_lines().unwrap_or_default()).unwrap_or_default());
                let group = self.creator_group(site, service, id)?;
                self.group_posts(&group, service)?
            }
            None => {
                let conn = self.db.conn()?;
                let mut st = conn.prepare("SELECT data FROM posts ORDER BY published DESC")?;
                let rows = st.query_map([], |r| json_col::<Post>(r.get(0)?))?;
                rows.flatten().collect()
            }
        };
        let mut out = TagPreview { line_counts: vec![0; all.len()], ..Default::default() };
        for p in &posts {
            out.posts_scanned += 1;
            let mut counts = vec![0; all.len()];
            let t = tag_post(&all, p, Some(&mut counts));
            for (a, b) in out.line_counts.iter_mut().zip(&counts) {
                *a += b;
            }
            if t.is_empty() || only.is_some_and(|i| counts.get(i).copied().unwrap_or(0) == 0) {
                continue;
            }
            out.tagged_posts += 1;
            if out.posts.len() < 200 {
                let file_names = p
                    .files
                    .iter()
                    .filter(|f| t.files.contains_key(&f.url))
                    .map(|f| (f.url.clone(), f.name.clone()))
                    .collect();
                out.posts.push(TagPreviewPost {
                    site: p.site,
                    service: p.service.clone(),
                    creator_id: p.creator_id.clone(),
                    post_id: p.id.clone(),
                    post_title: p.title.clone(),
                    published: p.published,
                    tags: t,
                    file_names,
                });
            }
        }
        out.line_counts.truncate(n_own);
        Ok(out)
    }
}

fn version_of(lines: &[TagLine]) -> String {
    let json = serde_json::to_string(lines).unwrap_or_default();
    hex::encode(&sha2::Sha256::digest(json.as_bytes())[..8])
}

fn store(conn: &crate::db::Conn, p: &Post, version: &str, t: &AutoTags) -> Result<()> {
    conn.execute(
        "INSERT INTO post_auto_tags (site, service, creator_id, post_id, version, data) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(site, service, creator_id, post_id) DO UPDATE SET version = excluded.version, data = excluded.data",
        params![p.site.as_str(), p.service, p.creator_id, p.id, version, serde_json::to_string(t)?],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, tag: &str, f: impl FnOnce(&mut TagLine)) -> TagLine {
        let mut l = TagLine { text: text.into(), tag: tag.into(), ..Default::default() };
        f(&mut l);
        l
    }

    #[test]
    fn lines_tag_posts_and_files() {
        let mut p: Post = serde_json::from_value(serde_json::json!({
            "site": "kemono", "service": "patreon", "creatorId": "1", "creatorName": null,
            "id": "9", "title": "Cherry Mouse Street #12", "text": "Starring Nami", "html": null,
            "published": 0, "added": 0, "files": [], "tags": ["cms", "Comic"], "isDetail": true,
            "prevId": null, "nextId": null
        }))
        .unwrap();
        let file = |url: &str, name: &str| -> crate::sites::MediaFile {
            serde_json::from_value(serde_json::json!({
                "url": url, "name": name, "kind": "image", "thumbUrl": null, "sha256": null,
                "size": null, "width": null, "height": null
            }))
            .unwrap()
        };
        p.files = vec![file("u1", "D.Va_pinup.png"), file("u2", "page_01.png")];
        let lines = compile_lines(&[
            line("Cherry Mouse Street", "series:Cherry Mouse Street", |l| l.title = true),
            line("d.va", "character:d.va", |l| l.filename = true),
            line("nami", "character:nami", |l| l.title = true),
            line("cms", "series:cherry mouse street", |l| l.tags = true),
        ])
        .unwrap();
        let mut hits = vec![0; 4];
        let t = tag_post(&lines, &p, Some(&mut hits));
        assert_eq!(t.post, vec!["series:cherry mouse street".to_string()]);
        assert_eq!(t.files.get("u1"), Some(&vec!["character:d.va".to_string()]));
        assert_eq!(t.files.get("u2"), None);
        // Nami is in the description, which this line doesn't look at.
        assert_eq!(hits, vec![2, 1, 0, 2]);
        assert_eq!(t.replaced, vec!["cms".to_string()]);
        assert_eq!(t.for_file("u1"), vec!["series:cherry mouse street".to_string(), "character:d.va".to_string()]);

        let desc = compile_lines(&[line("nami", "character:nami", |l| l.description = true)]).unwrap();
        assert_eq!(tag_post(&desc, &p, None).post, vec!["character:nami".to_string()]);
        // A line needs a tag and a place to look.
        assert!(compile_lines(&[line("x", "", |l| l.title = true)]).is_err());
        assert!(compile_lines(&[line("x", "y", |_| {})]).is_err());
    }
}
