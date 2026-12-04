//! Per-creator file-name rules: a regular expression, and files whose name
//! matches it are skipped by every download (post, creator, automatic).
//!
//! A rule belongs to the creator, so it also applies to the same creator on
//! the other sites (as linked in `creator_links`).

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use regex::Regex;
use serde::Serialize;

use crate::core::{library_file_ok, merge_external_files, Core};
use crate::db::{json_col, now};
use crate::error::{Error, Result};
use crate::sites::{MediaKind, Post, SiteId};

/// Compiled patterns, by their text.
static COMPILED: LazyLock<Mutex<HashMap<String, Regex>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The compiled form of `pattern`, or why it isn't a valid expression.
pub fn compile(pattern: &str) -> Result<Regex> {
    if let Some(r) = COMPILED.lock().unwrap().get(pattern) {
        return Ok(r.clone());
    }
    let r = regex::RegexBuilder::new(pattern)
        .size_limit(1 << 20)
        .build()
        .map_err(|e| Error::other(format!("Not a valid expression: {e}")))?;
    let mut map = COMPILED.lock().unwrap();
    if map.len() > 200 {
        map.clear();
    }
    map.insert(pattern.to_string(), r.clone());
    Ok(r)
}

/// The reason a file skipped by a rule shows on the post page.
pub const FILTERED: &str = "matches your file filter";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterMatch {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub post_id: String,
    pub post_title: String,
    pub published: i64,
    pub name: String,
    pub url: String,
    pub kind: MediaKind,
    pub thumb_url: Option<String>,
    pub thumbhash: Option<String>,
    pub size: Option<i64>,
    /// Set when the file is on disk.
    pub library_id: Option<i64>,
    /// The matched part of the name (or of `label` when that's what
    /// matched), as character offsets [start, end).
    pub hit: (usize, usize),
    /// For a host that makes up names (catbox): the text of the post's link
    /// to it, when the rule matched that instead of the name.
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterPreview {
    /// Matching files (the first few hundred), newest posts first.
    pub matches: Vec<FilterMatch>,
    pub match_count: usize,
    pub match_posts: usize,
    pub files_scanned: usize,
    pub posts_scanned: usize,
    /// Posts the sites say the creator has, where known (to tell whether
    /// the stored list is complete).
    pub posts_on_site: Option<i64>,
    /// Matching files on disk, and their size.
    pub on_disk: usize,
    pub on_disk_bytes: i64,
    /// The sites scanned (this creator and its linked counterparts).
    pub sites: Vec<SiteId>,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FilterResult {
    pub files: usize,
    pub bytes: i64,
}

const MAX_SHOWN: usize = 400;

/// Where `re` matches a file: in its name, or else in the text of the
/// post's link to it (catbox names are made up). The label is returned when
/// that's what matched.
fn find_in(
    re: &Regex,
    name: &str,
    label: Option<&String>,
) -> Option<((usize, usize), Option<String>)> {
    if let Some(m) = re.find(name) {
        return Some((char_range(name, m.start(), m.end()), None));
    }
    let label = label?;
    let m = re.find(label)?;
    Some((char_range(label, m.start(), m.end()), Some(label.clone())))
}

fn char_range(name: &str, start: usize, end: usize) -> (usize, usize) {
    (name[..start].chars().count(), name[..end].chars().count())
}

impl Core {
    /// This creator and the same creator on the other sites (as already
    /// linked; no lookups here).
    pub fn creator_group(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<Vec<(SiteId, String)>> {
        let conn = self.db.conn()?;
        let mut out = vec![(site, creator_id.to_string())];
        let mut st = conn.prepare_cached(
            "SELECT other_site, other_id FROM creator_links
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND other_id IS NOT NULL",
        )?;
        let rows = st.query_map(params![site.as_str(), service, creator_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (s, id) = row?;
            if let Ok(s) = SiteId::parse(&s) {
                if !out.contains(&(s, id.clone())) {
                    out.push((s, id));
                }
            }
        }
        Ok(out)
    }

    /// The creator's file filter: its own, or one set on a linked site.
    pub fn creator_filter(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<Option<String>> {
        let conn = self.db.conn()?;
        for (s, id) in self.creator_group(site, service, creator_id)? {
            let p: Option<String> = conn
                .query_row(
                    "SELECT pattern FROM creator_filters WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                    params![s.as_str(), service, id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(p) = p.filter(|p| !p.is_empty()) {
                return Ok(Some(p));
            }
        }
        Ok(None)
    }

    /// Files of `post` that the creator's filter skips.
    pub fn filtered_files(&self, post: &Post) -> Vec<String> {
        let Ok(Some(pattern)) = self.creator_filter(post.site, &post.service, &post.creator_id)
        else {
            return vec![];
        };
        let Ok(re) = compile(&pattern) else {
            return vec![];
        };
        let labels = crate::external::link_labels(post.html.as_deref().unwrap_or(""));
        post.files
            .iter()
            .filter(|f| find_in(&re, &f.name, labels.get(&f.url)).is_some())
            .map(|f| f.url.clone())
            .collect()
    }

    /// A stored post with the files it links to on other hosts, from what
    /// was found before (nothing is fetched).
    pub(crate) fn with_cached_extras(&self, conn: &crate::db::Conn, mut p: Post) -> Post {
        let links = crate::external::find_links(p.html.as_deref().unwrap_or(""), &p.text);
        let mut found = Vec::new();
        for link in links {
            let files: Option<String> = conn
                .query_row(
                    "SELECT files FROM external_links WHERE link = ?1",
                    [&link],
                    |r| r.get(0),
                )
                .optional()
                .ok()
                .flatten()
                .flatten();
            if let Some(f) = files.and_then(|f| serde_json::from_str(&f).ok()) {
                let f: Vec<crate::external::ExtFile> = f;
                found.extend(f);
            }
        }
        merge_external_files(&mut p, found);
        p
    }

    /// Every stored post of the creator on every linked site.
    fn group_posts(&self, group: &[(SiteId, String)], service: &str) -> Result<Vec<Post>> {
        let conn = self.db.conn()?;
        let mut out = Vec::new();
        let mut st = conn.prepare_cached(
            "SELECT data FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3
             ORDER BY published DESC",
        )?;
        for (site, id) in group {
            let rows = st.query_map(params![site.as_str(), service, id], |r| {
                json_col::<Post>(r.get(0)?)
            })?;
            for p in rows.flatten() {
                out.push(self.with_cached_extras(&conn, p));
            }
        }
        out.sort_by_key(|p| std::cmp::Reverse(p.published));
        Ok(out)
    }

    /// What `pattern` would catch among all the creator's files (on every
    /// linked site), with the matching files on disk.
    pub fn filter_preview(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        pattern: &str,
    ) -> Result<FilterPreview> {
        let re = compile(pattern)?;
        let group = self.creator_group(site, service, creator_id)?;
        let posts = self.group_posts(&group, service)?;
        let conn = self.db.conn()?;

        // Downloaded files of the group, by (site, post, url) and (post, name).
        let mut local: HashMap<(String, String, String), (i64, Option<i64>)> = HashMap::new();
        let mut local_by_name: HashMap<(String, String), (i64, Option<i64>)> = HashMap::new();
        let mut local_rows = Vec::new();
        {
            let mut st = conn.prepare_cached(
                "SELECT id, site, post_id, COALESCE(original_url, url), name, dest, size FROM library_files
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
            )?;
            for (s, id) in &group {
                let rows = st.query_map(params![s.as_str(), service, id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                        id.clone(),
                    ))
                })?;
                for row in rows.flatten() {
                    if !library_file_ok(&row.5, row.6) {
                        continue;
                    }
                    local.insert(
                        (row.1.clone(), row.2.clone(), row.3.clone()),
                        (row.0, row.6),
                    );
                    local_by_name.insert((row.2.clone(), row.4.clone()), (row.0, row.6));
                    local_rows.push(row);
                }
            }
        }

        let mut matches = Vec::new();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        let mut match_posts = HashSet::new();
        let mut counted_local = HashSet::new();
        let (mut files_scanned, mut match_count, mut on_disk, mut on_disk_bytes) = (0, 0, 0, 0i64);
        let mut posts_scanned = HashSet::new();
        for p in &posts {
            posts_scanned.insert(p.id.clone());
            let labels = crate::external::link_labels(p.html.as_deref().unwrap_or(""));
            for f in &p.files {
                // The same post on two sites lists the same files.
                if !seen.insert((p.id.clone(), f.name.clone())) {
                    continue;
                }
                files_scanned += 1;
                let Some((m, label)) = find_in(&re, &f.name, labels.get(&f.url)) else {
                    continue;
                };
                match_count += 1;
                match_posts.insert(p.id.clone());
                let lib = local
                    .get(&(p.site.as_str().to_string(), p.id.clone(), f.url.clone()))
                    .or_else(|| local_by_name.get(&(p.id.clone(), f.name.clone())))
                    .copied();
                if let Some((id, size)) = lib {
                    if counted_local.insert(id) {
                        on_disk += 1;
                        on_disk_bytes += size.unwrap_or(0);
                    }
                }
                if matches.len() < MAX_SHOWN {
                    matches.push(FilterMatch {
                        site: p.site,
                        service: p.service.clone(),
                        creator_id: p.creator_id.clone(),
                        post_id: p.id.clone(),
                        post_title: crate::paths::post_title(&p),
                        published: p.published,
                        name: f.name.clone(),
                        url: f.url.clone(),
                        kind: f.kind,
                        thumb_url: f.thumb_url.clone(),
                        thumbhash: f.thumbhash.clone(),
                        size: f.size,
                        library_id: lib.map(|l| l.0),
                        hit: m,
                        label,
                    });
                }
            }
        }
        // Downloaded files of posts that aren't stored any more.
        for row in &local_rows {
            if counted_local.contains(&row.0) || seen.contains(&(row.2.clone(), row.4.clone())) {
                continue;
            }
            if re.is_match(&row.4) {
                counted_local.insert(row.0);
                on_disk += 1;
                on_disk_bytes += row.6.unwrap_or(0);
            }
        }

        let posts_on_site: Option<i64> = group
            .iter()
            .filter_map(|(s, id)| {
                conn.query_row(
                    "SELECT post_count FROM creators WHERE site = ?1 AND service = ?2 AND id = ?3",
                    params![s.as_str(), service, id],
                    |r| r.get::<_, Option<i64>>(0),
                )
                .optional()
                .ok()
                .flatten()
                .flatten()
            })
            .max();
        Ok(FilterPreview {
            match_count,
            matches,
            match_posts: match_posts.len(),
            files_scanned,
            posts_scanned: posts_scanned.len(),
            posts_on_site,
            on_disk,
            on_disk_bytes,
            sites: group.iter().map(|g| g.0).collect(),
        })
    }

    /// Save (or with an empty pattern, remove) the creator's filter on every
    /// linked site. Queued downloads it now skips are removed, and
    /// downloaded posts count as complete without the skipped files.
    pub fn set_creator_filter(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        pattern: &str,
    ) -> Result<FilterResult> {
        let pattern = pattern.trim();
        if !pattern.is_empty() {
            compile(pattern)?;
        }
        let group = self.creator_group(site, service, creator_id)?;
        {
            let conn = self.db.conn()?;
            for (s, id) in &group {
                if pattern.is_empty() {
                    conn.execute(
                        "DELETE FROM creator_filters WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                        params![s.as_str(), service, id],
                    )?;
                } else {
                    conn.execute(
                        "INSERT INTO creator_filters (site, service, creator_id, pattern, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(site, service, creator_id) DO UPDATE SET
                           pattern = excluded.pattern, updated_at = excluded.updated_at",
                        params![s.as_str(), service, id, pattern, now()],
                    )?;
                }
            }
        }
        let mut removed = FilterResult::default();
        if !pattern.is_empty() {
            let re = compile(pattern)?;
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT id, name, total_bytes FROM downloads
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3
                   AND status IN ('queued', 'paused', 'failed')",
            )?;
            let mut ids = Vec::new();
            for (s, id) in &group {
                let rows = st.query_map(params![s.as_str(), service, id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                    ))
                })?;
                for (dl, name, size) in rows.flatten() {
                    // Queue entries are named "01 file.mp4"; match the file's own name too.
                    let bare = name.split_once(' ').map(|x| x.1).unwrap_or(&name);
                    if re.is_match(&name) || re.is_match(bare) {
                        ids.push(dl);
                        removed.files += 1;
                        removed.bytes += size.unwrap_or(0);
                    }
                }
            }
            drop(st);
            for id in ids {
                conn.execute("DELETE FROM downloads WHERE id = ?1", [id])?;
            }
        }
        self.recount_group_posts(&group, service)?;
        Ok(removed)
    }

    /// Downloaded posts' file counts after a filter change, from the
    /// stored posts (and files they link to, as found before).
    pub(crate) fn recount_group_posts(
        &self,
        group: &[(SiteId, String)],
        service: &str,
    ) -> Result<()> {
        let conn = self.db.conn()?;
        for (s, id) in group {
            let ids: Vec<String> = conn
                .prepare_cached(
                    "SELECT post_id FROM library_posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                )?
                .query_map(params![s.as_str(), service, id], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            for post_id in ids {
                let p: Option<Post> = conn
                    .query_row(
                        "SELECT data FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND id = ?4",
                        params![s.as_str(), service, id, post_id],
                        |r| json_col::<Post>(r.get(0)?),
                    )
                    .optional()?;
                let Some(p) = p else { continue };
                let p = self.with_cached_extras(&conn, p);
                let skipped = self.skip_list(&p).len();
                conn.execute(
                    "UPDATE library_posts SET file_count = ?5
                     WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                    params![
                        s.as_str(),
                        service,
                        id,
                        post_id,
                        p.files.len().saturating_sub(skipped) as i64
                    ],
                )?;
            }
        }
        Ok(())
    }

    /// Delete from disk every downloaded file of the creator (on every
    /// linked site) whose name matches `pattern`. They aren't added to the
    /// deleted-files list: the filter keeps them out, and removing the
    /// filter lets them be downloaded again.
    pub fn delete_filtered_files(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        pattern: &str,
    ) -> Result<FilterResult> {
        let re = compile(pattern.trim())?;
        let group = self.creator_group(site, service, creator_id)?;
        let conn = self.db.conn()?;
        let mut out = FilterResult::default();
        let mut gone = Vec::new();
        {
            let mut st = conn.prepare(
                "SELECT id, name, dest, size, post_id, COALESCE(original_url, url) FROM library_files
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
            )?;
            // Link texts of each post (for catbox's made-up names).
            let mut labels: HashMap<(SiteId, String), HashMap<String, String>> = HashMap::new();
            for (s, id) in &group {
                let rows = st.query_map(params![s.as_str(), service, id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                })?;
                for (lib, name, dest, size, post_id, url) in rows.flatten() {
                    let hit = re.is_match(&name)
                        || (crate::external::detect(&url).is_some_and(|h| h.generated_names())
                            && {
                                let l = labels.entry((*s, post_id.clone())).or_insert_with(|| {
                                conn.query_row(
                                    "SELECT data FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND id = ?4",
                                    params![s.as_str(), service, id, post_id],
                                    |r| json_col::<Post>(r.get(0)?),
                                )
                                .ok()
                                .map(|p| crate::external::link_labels(p.html.as_deref().unwrap_or("")))
                                .unwrap_or_default()
                            });
                                l.get(&url).is_some_and(|t| re.is_match(t))
                            });
                    if hit {
                        gone.push((lib, dest, size));
                    }
                }
            }
        }
        for (lib, dest, size) in gone {
            match std::fs::remove_file(&dest) {
                Ok(()) => {
                    out.files += 1;
                    out.bytes += size.unwrap_or(0);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    log::warn!("could not delete {dest}: {e}");
                    continue;
                }
            }
            conn.execute("DELETE FROM library_files WHERE id = ?1", [lib])?;
            conn.execute("DELETE FROM downloads WHERE dest = ?1", [&dest])?;
        }
        log::info!(
            "deleted {} files ({} bytes) matching the file filter",
            out.files,
            out.bytes
        );
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_and_reports_bad_patterns() {
        assert!(compile(r"\bAlt\b")
            .unwrap()
            .is_match("Shion 047 Full Alt (4K) EVILBAKA.mp4"));
        assert!(!compile(r"\bAlt\b")
            .unwrap()
            .is_match("Shion 047 Full (4K) EVILBAKA.mp4"));
        assert!(compile("(?i)alt").unwrap().is_match("ALT.mp4"));
        assert!(compile("(unclosed").is_err());
    }

    #[test]
    fn hit_offsets_are_characters() {
        let name = "ドール Alt.mp4";
        let m = compile("Alt").unwrap().find(name).unwrap();
        assert_eq!(char_range(name, m.start(), m.end()), (4, 7));
    }
}
