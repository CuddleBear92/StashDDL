//! Per-creator file rules: ranked lines that skip or keep files of a post
//! by a word (or regular expression) in their name. The first line that
//! matches a file decides. A line can ask for a "twin": it then only applies
//! when the post also has the same file without that word (the other
//! version), so `Dark` skips `Elf_Dark.png` only when `Elf.png` is there.
//!
//! Keep lines win over the built-in skips (preview GIFs, RedGifs copies,
//! lower resolutions). The rules belong to the creator, so they also apply
//! to the same creator on the other sites (as linked in `creator_links`).

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::core::{merge_external_files, Core};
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

/// The start of the reason a file skipped by a rule shows on the post page.
pub const FILTERED: &str = "matches your file rule";

/// How rules are stored (older versions kept one bare expression).
const STORED: &str = "rules:";

/// One line of a creator's file rules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FileRule {
    /// Keep (rather than skip) the files it matches.
    #[serde(default)]
    pub keep: bool,
    /// A word or phrase (any case, whole words), or a regular expression.
    pub text: String,
    #[serde(default)]
    pub regex: bool,
    /// Only when the post also has the same file without this word.
    #[serde(default)]
    pub twin: bool,
    /// With `twin`: files it skips whose twins are one file (the same file
    /// on two hosts) are one file too.
    #[serde(default = "yes")]
    pub merge: bool,
    /// Neither skip nor keep: only pair the versions (always with a twin),
    /// so both download and are known as versions of each other.
    #[serde(default)]
    pub pair: bool,
}

fn yes() -> bool {
    true
}

/// A rule ready to match: the expression and which group is the hit.
#[derive(Clone)]
pub struct Compiled {
    re: Regex,
    group: usize,
}

impl Compiled {
    pub fn is_match(&self, s: &str) -> bool {
        self.re.is_match(s)
    }
}

impl FileRule {
    pub fn compile(&self) -> Result<Compiled> {
        let t = self.text.trim();
        if t.is_empty() {
            return Err(Error::other("A rule has no text"));
        }
        if self.regex {
            return Ok(Compiled { re: compile(t)?, group: 0 });
        }
        // Whole words: a word character at either end must not continue
        // into a longer word ("Alt" isn't "Alternative"); `_`, `-`, spaces
        // and brackets separate.
        let w = |c: char| c.is_alphanumeric();
        let pre = if t.chars().next().is_some_and(w) { r"(?:^|[^\p{L}\p{N}])" } else { "" };
        let post = if t.chars().last().is_some_and(w) { r"(?:[^\p{L}\p{N}]|$)" } else { "" };
        Ok(Compiled {
            re: compile(&format!("(?i){pre}({}){post}", regex::escape(t)))?,
            group: 1,
        })
    }
}

fn parse_stored(p: &str) -> Vec<FileRule> {
    let p = p.trim();
    if p.is_empty() {
        return vec![];
    }
    match p.strip_prefix(STORED) {
        Some(json) => serde_json::from_str(json).unwrap_or_default(),
        // Before rules: one expression, skipping every file it matched.
        None => vec![FileRule { keep: false, text: p.to_string(), regex: true, twin: false, merge: true, pair: false }],
    }
}

/// What a rule decided for a file.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Verdict {
    /// Index of the rule (the first that applied).
    pub rule: usize,
    pub keep: bool,
    /// A pair line: neither skipped nor kept, only paired.
    pub pair: bool,
    /// The matched word, as written in the name ("Black").
    pub word: String,
    /// The word that sets the twin apart ("White"), when it has one.
    pub twin_word: Option<String>,
    /// The matched part of the name (or of `label`), as character offsets.
    pub hit: (usize, usize),
    /// The post's link text, when that's what matched (catbox).
    pub label: Option<String>,
    /// For a twin rule: the other version's name.
    pub twin: Option<String>,
    /// ... and its index among the post's files.
    #[serde(skip)]
    pub twin_at: Option<usize>,
}

/// Where a rule matches a file: in its name, or else in the text of the
/// post's link to it (catbox names are made up). The label is returned when
/// that's what matched.
fn find_in(
    c: &Compiled,
    name: &str,
    label: Option<&String>,
) -> Option<((usize, usize), Option<String>)> {
    let find = |s: &str| {
        let caps = c.re.captures(s)?;
        let m = caps.get(c.group).or_else(|| caps.get(0))?;
        Some(char_range(s, m.start(), m.end()))
    };
    if let Some(r) = find(name) {
        return Some((r, None));
    }
    let label = label?;
    find(label).map(|r| (r, Some(label.clone())))
}

fn char_range(name: &str, start: usize, end: usize) -> (usize, usize) {
    (name[..start].chars().count(), name[..end].chars().count())
}

/// A name for comparing versions: no extension, case, or separators.
fn twin_key(name: &str) -> String {
    let stem = match name.rfind('.') {
        Some(i) if (1..=5).contains(&(name.len() - i - 1))
            && name[i + 1..].chars().all(|c| c.is_ascii_alphanumeric()) => &name[..i],
        _ => name,
    };
    stem.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// `text` without the characters in `hit`.
fn without(text: &str, hit: (usize, usize)) -> String {
    text.chars()
        .enumerate()
        .filter(|(i, _)| *i < hit.0 || *i >= hit.1)
        .map(|x| x.1)
        .collect()
}

/// When `other` is `text` with only the part at `hit` (character offsets)
/// different, ignoring case: that part of `other`, without what it shares
/// with the matched part at its ends ("A" for "ComboB" against "ComboA").
/// The rest has to be enough of the name to tell (three characters), and the
/// different part short.
fn differs_only_in(text: &str, hit: (usize, usize), other: &str) -> Option<String> {
    let t: Vec<char> = text.chars().collect();
    let o: Vec<char> = other.chars().collect();
    let same = |a: char, b: char| a.to_lowercase().eq(b.to_lowercase());
    let (pre, suf) = (&t[..hit.0], &t[hit.1..]);
    if pre.len() + suf.len() < 3 || o.len() <= pre.len() + suf.len() {
        return None;
    }
    if !pre.iter().zip(&o).all(|(a, b)| same(*a, *b))
        || !suf.iter().rev().zip(o.iter().rev()).all(|(a, b)| same(*a, *b))
    {
        return None;
    }
    let mid = &o[pre.len()..o.len() - suf.len()];
    let word = &t[hit.0..hit.1];
    if mid.len() > word.len() + 8 {
        return None;
    }
    // The part that differs, without the ends the two share.
    let lead = word.iter().zip(mid).take_while(|(a, b)| same(**a, **b)).count();
    let trail = word[lead..]
        .iter()
        .rev()
        .zip(mid[lead..].iter().rev())
        .take_while(|(a, b)| same(**a, **b))
        .count();
    let diff: String = mid[lead..mid.len() - trail].iter().collect();
    if mid[lead..mid.len() - trail].is_empty() && word[lead..word.len() - trail].is_empty() {
        return None; // the same name
    }
    Some(if diff.is_empty() { mid.iter().collect() } else { diff })
}

/// Where a rule matched (character offsets) and the link text, if that's what matched.
type Hit = ((usize, usize), Option<String>);

/// The rules' verdict on each file of a post (`(name, link text)`), in
/// order. A twin rule applies when another file of the post has the same
/// name without its word, or without a word another rule matched in it
/// (`Elf_Orc.png` is the twin of `Elf_Human.png` when both words are rules).
pub fn judge(
    rules: &[(FileRule, Compiled)],
    files: &[(&str, Option<&String>)],
) -> Vec<Option<Verdict>> {
    let hits: Vec<Vec<Option<Hit>>> = files
        .iter()
        .map(|(name, label)| rules.iter().map(|(_, c)| find_in(c, name, *label)).collect())
        .collect();
    // Each file's comparable names: as is, and without each rule's word.
    // Each comparable name with the word taken out to get it, if any.
    type Key = (Option<usize>, String, Option<String>);
    let keys: Vec<Vec<Key>> = files
        .iter()
        .enumerate()
        .map(|(i, (name, label))| {
            let mut k: Vec<Key> = vec![(None, twin_key(name), None)];
            if let Some(l) = label {
                k.push((None, twin_key(l), None));
            }
            // Without any one of its words: `x_white_post` for `x_black_post`.
            let words: Vec<&str> =
                name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
            let stem_words = words.len().saturating_sub(usize::from(name.contains('.')));
            if stem_words > 1 {
                for skip in 0..stem_words {
                    let rest: String = words
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i != skip && *i < stem_words)
                        .map(|(_, w)| w.to_lowercase())
                        .collect();
                    k.push((None, rest, Some(words[skip].to_string())));
                }
            }
            for (r, h) in hits[i].iter().enumerate() {
                if let Some((hit, lab)) = h {
                    let text = lab.as_deref().unwrap_or(name);
                    let word: String = text.chars().skip(hit.0).take(hit.1 - hit.0).collect();
                    k.push((Some(r), twin_key(&without(text, *hit)), Some(word)));
                }
            }
            k
        })
        .collect();
    files
        .iter()
        .enumerate()
        .map(|(i, (name, _))| {
            for (r, (rule, _)) in rules.iter().enumerate() {
                let Some((hit, label)) = &hits[i][r] else { continue };
                let mut twin = None;
                let mut twin_at = None;
                let mut twin_word = None;
                if rule.twin || rule.pair {
                    let text = label.as_deref().unwrap_or(name);
                    let key = twin_key(&without(text, *hit));
                    let found = (!key.is_empty())
                        .then(|| {
                            (0..files.len()).find_map(|j| {
                                // The other version: without this line's word.
                                if j == i || hits[j][r].is_some() {
                                    return None;
                                }
                                keys[j]
                                    .iter()
                                    .find(|(kr, k, _)| *kr != Some(r) && *k == key)
                                    .map(|x| (j, x.2.clone()))
                            })
                        })
                        .flatten();
                    // A name that differs only where this line matched
                    // ("ComboBFixed2" and "ComboAFixed2", "Scene4B.mp4" and
                    // "Scene4A.mp4"): the version is inside a word.
                    let found = found.or_else(|| {
                        (0..files.len()).find_map(|j| {
                            if j == i || hits[j][r].is_some() {
                                return None;
                            }
                            let other = if label.is_some() { files[j].1?.as_str() } else { files[j].0 };
                            differs_only_in(text, *hit, other).map(|w| (j, Some(w)))
                        })
                    });
                    // Links whose text is only the word ("(Black)" next
                    // to "(White)", files with made-up names): the nearest
                    // link whose text is one other word.
                    let one_word = |l: &str| {
                        let w: Vec<&str> =
                            l.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
                        (w.len() == 1).then(|| w[0].to_string())
                    };
                    let found = found.or_else(|| {
                        if !key.is_empty() {
                            return None;
                        }
                        label.as_deref().and_then(one_word)?;
                        (0..files.len())
                            .filter(|&j| j != i && hits[j][r].is_none())
                            .filter_map(|j| Some((j, one_word(files[j].1?)?)))
                            .min_by_key(|(j, _)| j.abs_diff(i))
                            .map(|(j, w)| (j, Some(w)))
                    });
                    let Some((j, w)) = found else { continue };
                    twin = Some(files[j].0.to_string());
                    twin_at = Some(j);
                    twin_word = w;
                }
                return Some(Verdict {
                    rule: r,
                    keep: rule.keep && !rule.pair,
                    pair: rule.pair,
                    word: label
                        .as_deref()
                        .unwrap_or(name)
                        .chars()
                        .skip(hit.0)
                        .take(hit.1 - hit.0)
                        .collect(),
                    twin_word,
                    hit: *hit,
                    label: label.clone(),
                    twin,
                    twin_at,
                });
            }
            None
        })
        .collect()
}

/// Two versions of a file in a post, as a twin or pair line found them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TwinPair {
    /// The file the line matched, and its word ("Black").
    pub url: String,
    pub word: String,
    /// The other version, and the word that sets it apart ("White"), if any.
    pub twin: String,
    pub twin_word: Option<String>,
    /// The line skips `url`.
    pub skipped: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RuleSplit {
    pub skip: Vec<crate::variants::SkippedFile>,
    pub keep: Vec<String>,
    pub pairs: Vec<TwinPair>,
}

/// The reason shown for a file a rule skips.
pub fn skip_reason(rule: &FileRule, v: &Verdict) -> String {
    match &v.twin {
        Some(t) => format!("{FILTERED} “{}” (the other version: “{t}”)", rule.text.trim()),
        None => format!("{FILTERED} “{}”", rule.text.trim()),
    }
}

/// A file of a post in the rules preview.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleFile {
    pub name: String,
    pub url: String,
    pub kind: MediaKind,
    pub thumb_url: Option<String>,
    pub thumbhash: Option<String>,
    pub size: Option<i64>,
    /// Set when the file is on disk.
    pub library_id: Option<i64>,
    /// "skip", "keep", "pair" or "" (no rule).
    pub verdict: &'static str,
    /// The user rule that decided, if one did.
    pub rule: Option<usize>,
    /// A built-in skip (preview GIF, RedGifs copy), when that decided.
    pub builtin: Option<String>,
    pub hit: Option<(usize, usize)>,
    pub label: Option<String>,
    pub twin: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RulePost {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub post_id: String,
    pub post_title: String,
    pub published: i64,
    pub files: Vec<RuleFile>,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FilterPreview {
    /// Posts where a rule decided something (the newest few hundred), with
    /// all their files so both versions show.
    pub posts: Vec<RulePost>,
    pub skip_count: usize,
    pub keep_count: usize,
    pub pair_count: usize,
    pub match_posts: usize,
    /// Files each rule decided.
    pub rule_counts: Vec<usize>,
    pub gif_count: usize,
    pub redgifs_count: usize,
    pub files_scanned: usize,
    pub posts_scanned: usize,
    /// Posts the sites say the creator has, where known (to tell whether
    /// the stored list is complete).
    pub posts_on_site: Option<i64>,
    /// Skipped files on disk, and their size.
    pub on_disk: usize,
    pub on_disk_bytes: i64,
    /// The sites scanned (this creator and its linked counterparts).
    pub sites: Vec<SiteId>,
    /// Files saving these rules adds to the blacklist (by hash, so copies
    /// elsewhere are skipped too), and takes off it.
    pub block_add: usize,
    pub block_remove: usize,
    #[serde(skip)]
    disk_ids: Vec<(i64, Option<i64>)>,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FilterResult {
    pub files: usize,
    pub bytes: i64,
    /// Files added to and taken off the blacklist.
    pub blocked: usize,
    pub unblocked: usize,
}

/// A file a rule skips, as listed on the blacklist.
pub(crate) struct RuleBlock {
    pub name: String,
    pub site: SiteId,
    pub creator_id: String,
    pub post_id: String,
    pub url: String,
}

/// The file's SHA-256, when known before downloading.
pub(crate) fn file_sha(f: &crate::sites::MediaFile) -> Option<String> {
    f.sha256
        .clone()
        .or_else(|| crate::download::sha_in_path(&f.url))
        .map(|h| h.to_ascii_lowercase())
}

const MAX_POSTS: usize = 200;

fn compile_all(rules: &[FileRule]) -> Result<Vec<(FileRule, Compiled)>> {
    rules
        .iter()
        .filter(|r| !r.text.trim().is_empty())
        .map(|r| Ok((r.clone(), r.compile()?)))
        .collect()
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


    /// The creator's file rules: its own, or those set on a linked site.
    pub fn creator_filter(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<Vec<FileRule>> {
        let group = self.creator_group(site, service, creator_id)?;
        let conn = self.db.conn()?;
        for (s, id) in group {
            let p: Option<String> = conn
                .query_row(
                    "SELECT pattern FROM creator_filters WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                    params![s.as_str(), service, id],
                    |r| r.get(0),
                )
                .optional()?;
            let rules = parse_stored(p.as_deref().unwrap_or(""));
            if !rules.is_empty() {
                return Ok(rules);
            }
        }
        Ok(vec![])
    }

    fn rule_verdicts(&self, rules: &[(FileRule, Compiled)], post: &Post) -> Vec<Option<Verdict>> {
        if rules.is_empty() {
            return vec![None; post.files.len()];
        }
        let labels = crate::external::link_labels(post.html.as_deref().unwrap_or(""));
        let files: Vec<(&str, Option<&String>)> =
            post.files.iter().map(|f| (f.name.as_str(), labels.get(&f.url))).collect();
        judge(rules, &files)
    }

    /// Files of `post` the creator's rules skip (with why), those they
    /// keep whatever the built-in skips say, and the versions they paired.
    pub fn file_rule_split(&self, post: &Post) -> (Vec<crate::variants::SkippedFile>, Vec<String>) {
        let s = self.file_rules_of(post);
        (s.skip, s.keep)
    }

    pub fn file_rules_of(&self, post: &Post) -> RuleSplit {
        let rules = self
            .creator_filter(post.site, &post.service, &post.creator_id)
            .ok()
            .and_then(|r| compile_all(&r).ok())
            .unwrap_or_default();
        let mut out = RuleSplit::default();
        let (skip, keep) = (&mut out.skip, &mut out.keep);
        for (f, v) in post.files.iter().zip(self.rule_verdicts(&rules, post)) {
            let Some(v) = v else { continue };
            if let Some(j) = v.twin_at {
                out.pairs.push(TwinPair {
                    url: f.url.clone(),
                    word: v.word.clone(),
                    twin: post.files[j].url.clone(),
                    twin_word: v.twin_word.clone(),
                    skipped: !v.keep && !v.pair,
                });
            }
            if v.pair {
                continue;
            }
            if v.keep {
                keep.push(f.url.clone());
            } else {
                let rule = &rules[v.rule].0;
                skip.push(crate::variants::SkippedFile {
                    url: f.url.clone(),
                    reason: skip_reason(rule, &v),
                    twin: v
                        .twin_at
                        .filter(|_| rule.merge)
                        .map(|j| post.files[j].url.clone()),
                });
            }
        }
        out
    }
    /// A stored post with the files it links to on other hosts, from what
    /// was found before (nothing is fetched).
    pub(crate) fn with_cached_extras(&self, conn: &crate::db::Conn, mut p: Post) -> Post {
        let links = crate::external::post_links(&p);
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
            found.extend(crate::gofile_browser::files_for(conn, &link));
        }
        merge_external_files(&mut p, found);
        p
    }

    /// Every stored post of the creator on every linked site.
    pub(crate) fn group_posts(&self, group: &[(SiteId, String)], service: &str) -> Result<Vec<Post>> {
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


    /// What `rules` (and the built-in preview-GIF and RedGifs skips, as
    /// given) would do to all the creator's files on every linked site.
    pub fn filter_preview(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        rules: &[FileRule],
        gifs: bool,
        redgifs: bool,
    ) -> Result<FilterPreview> {
        let rules = compile_all(rules)?;
        let group = self.creator_group(site, service, creator_id)?;
        let posts = self.group_posts(&group, service)?;
        let conn = self.db.conn()?;

        // Downloaded files of the group, by (site, post, url) and (post, name).
        let mut local: HashMap<(String, String, String), (i64, Option<i64>)> = HashMap::new();
        let mut local_by_name: HashMap<(String, String), (i64, Option<i64>)> = HashMap::new();
        let mut local_rows = Vec::new();
        {
            let mut st = conn.prepare_cached(
                "SELECT id, site, post_id, COALESCE(original_url, url), name, size FROM library_files
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND missing_at IS NULL",
            )?;
            for (s, id) in &group {
                let rows = st.query_map(params![s.as_str(), service, id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                    ))
                })?;
                for row in rows.flatten() {
                    local.insert((row.1.clone(), row.2.clone(), row.3.clone()), (row.0, row.5));
                    local_by_name.insert((row.2.clone(), row.4.clone()), (row.0, row.5));
                    local_rows.push(row);
                }
            }
        }
        drop(conn);

        let mut out = FilterPreview {
            rule_counts: vec![0; rules.len()],
            sites: group.iter().map(|g| g.0).collect(),
            ..Default::default()
        };
        let mut seen_posts = HashSet::new();
        let mut seen_names: HashSet<(String, String)> = HashSet::new();
        let mut counted_local = HashSet::new();
        let mut want: HashSet<String> = HashSet::new();
        for p in &posts {
            // The same post on two sites lists the same files.
            if !seen_posts.insert(p.id.clone()) {
                continue;
            }
            out.posts_scanned += 1;
            out.files_scanned += p.files.len();
            let verdicts = self.rule_verdicts(&rules, p);
            let gif_skips: Vec<String> = if gifs {
                crate::variants::skipped(&p.files, false, true).into_iter().map(|x| x.url).collect()
            } else {
                vec![]
            };
            let rg_skips = if redgifs { self.redgifs_copies(p) } else { vec![] };
            let mut files = Vec::new();
            let mut any = false;
            for (f, v) in p.files.iter().zip(verdicts) {
                seen_names.insert((p.id.clone(), f.name.clone()));
                let builtin = if v.is_some() {
                    None
                } else if gif_skips.contains(&f.url) {
                    out.gif_count += 1;
                    Some("Preview GIF".to_string())
                } else if rg_skips.contains(&f.url) {
                    out.redgifs_count += 1;
                    Some("RedGifs copy".to_string())
                } else {
                    None
                };
                let verdict = match (&v, &builtin) {
                    (Some(v), _) if v.pair => "pair",
                    (Some(v), _) if v.keep => "keep",
                    (Some(_), _) | (None, Some(_)) => "skip",
                    _ => "",
                };
                if let Some(v) = &v {
                    out.rule_counts[v.rule] += 1;
                    if !v.keep && !v.pair {
                        want.extend(file_sha(f));
                    }
                }
                match verdict {
                    "keep" => out.keep_count += 1,
                    "pair" => out.pair_count += 1,
                    "skip" => out.skip_count += 1,
                    _ => {}
                }
                any |= !verdict.is_empty();
                let lib = local
                    .get(&(p.site.as_str().to_string(), p.id.clone(), f.url.clone()))
                    .or_else(|| local_by_name.get(&(p.id.clone(), f.name.clone())))
                    .copied();
                if verdict == "skip" {
                    if let Some((id, size)) = lib {
                        if counted_local.insert(id) {
                            out.on_disk += 1;
                            out.on_disk_bytes += size.unwrap_or(0);
                            out.disk_ids.push((id, size));
                        }
                    }
                }
                files.push(RuleFile {
                    name: f.name.clone(),
                    url: f.url.clone(),
                    kind: f.kind,
                    thumb_url: f.thumb_url.clone(),
                    thumbhash: f.thumbhash.clone(),
                    size: f.size,
                    library_id: lib.map(|l| l.0),
                    verdict,
                    rule: v.as_ref().map(|v| v.rule),
                    builtin,
                    hit: v.as_ref().map(|v| v.hit),
                    label: v.as_ref().and_then(|v| v.label.clone()),
                    twin: v.and_then(|v| v.twin),
                });
            }
            if any {
                out.match_posts += 1;
                if out.posts.len() < MAX_POSTS {
                    out.posts.push(RulePost {
                        site: p.site,
                        service: p.service.clone(),
                        creator_id: p.creator_id.clone(),
                        post_id: p.id.clone(),
                        post_title: crate::paths::post_title(p),
                        published: p.published,
                        files,
                    });
                }
            }
        }
        // Downloaded files of posts that aren't stored any more: only rules
        // that don't need the rest of the post can tell.
        for row in &local_rows {
            if counted_local.contains(&row.0) || seen_names.contains(&(row.2.clone(), row.4.clone())) {
                continue;
            }
            let first = rules.iter().find(|(r, c)| !r.twin && find_in(c, &row.4, None).is_some());
            if first.is_some_and(|(r, _)| !r.keep) {
                counted_local.insert(row.0);
                out.on_disk += 1;
                out.on_disk_bytes += row.5.unwrap_or(0);
                out.disk_ids.push((row.0, row.5));
            }
        }

        let have = self.rule_blocks_of(&group, service)?;
        out.block_add = want.iter().filter(|h| !have.contains(*h) && !self.hash_blocked(h)).count();
        out.block_remove = have.difference(&want).count();

        let conn = self.db.conn()?;
        out.posts_on_site = group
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
        Ok(out)
    }

    /// Save (or with no rules, remove) the creator's file rules on every
    /// linked site. Queued downloads they now skip are removed, and
    /// downloaded posts count as complete without the skipped files.
    pub fn set_creator_filter(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        rules: &[FileRule],
    ) -> Result<FilterResult> {
        let rules: Vec<FileRule> = rules
            .iter()
            .filter(|r| !r.text.trim().is_empty())
            .map(|r| FileRule { text: r.text.trim().to_string(), ..r.clone() })
            .collect();
        compile_all(&rules)?;
        let group = self.creator_group(site, service, creator_id)?;
        let stored = format!("{STORED}{}", serde_json::to_string(&rules).unwrap_or_default());
        {
            let conn = self.db.conn()?;
            for (s, id) in &group {
                if rules.is_empty() {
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
                        params![s.as_str(), service, id, stored, now()],
                    )?;
                }
            }
        }
        let mut removed = FilterResult::default();
        if rules.iter().any(|r| !r.keep) {
            let conn = self.db.conn()?;
            let mut queued = Vec::new();
            {
                let mut st = conn.prepare(
                    "SELECT id, post_id, url, total_bytes FROM downloads
                     WHERE site = ?1 AND service = ?2 AND creator_id = ?3
                       AND status IN ('queued', 'paused', 'failed')",
                )?;
                for (s, id) in &group {
                    let rows = st.query_map(params![s.as_str(), service, id], |r| {
                        Ok((
                            *s,
                            id.clone(),
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<i64>>(3)?,
                        ))
                    })?;
                    queued.extend(rows.flatten());
                }
            }
            let mut skips: HashMap<(SiteId, String), Vec<String>> = HashMap::new();
            let mut gone = Vec::new();
            for (s, cid, dl, post_id, url, size) in queued {
                let skip = skips.entry((s, post_id.clone())).or_insert_with(|| {
                    Self::cached_post_on(&conn, s, service, &cid, &post_id)
                        .ok()
                        .flatten()
                        .map(|p| {
                            let p = self.with_cached_extras(&conn, p);
                            self.file_rule_split(&p).0.into_iter().map(|x| x.url).collect()
                        })
                        .unwrap_or_default()
                });
                if skip.contains(&url) {
                    gone.push(dl);
                    removed.files += 1;
                    removed.bytes += size.unwrap_or(0);
                }
            }
            for id in gone {
                conn.execute("DELETE FROM downloads WHERE id = ?1", [id])?;
            }
            if removed.files > 0 {
                use tauri::Emitter;
                let _ = self.app.emit("downloads-changed", ());
            }
        }
        let (blocked, unblocked) = self.sync_rule_blocks(&group, service)?;
        removed.blocked = blocked;
        removed.unblocked = unblocked;
        self.recount_group_posts(&group, service)?;
        Ok(removed)
    }

    /// Once after the update that added it: the blacklist entries of every
    /// creator's saved file rules.
    pub fn sync_all_rule_blocks(&self) -> Result<()> {
        let pending = {
            let conn = self.db.conn()?;
            conn.query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'rule_blocks_pending'",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some()
        };
        if !pending {
            return Ok(());
        }
        let creators: Vec<(String, String, String)> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare("SELECT site, service, creator_id FROM creator_filters")?;
            let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.flatten().collect()
        };
        let mut done: HashSet<(SiteId, String)> = HashSet::new();
        let mut added = 0;
        for (site, service, id) in creators {
            let Ok(site) = SiteId::parse(&site) else { continue };
            if done.contains(&(site, id.clone())) {
                continue;
            }
            let group = self.creator_group(site, &service, &id)?;
            done.extend(group.iter().cloned());
            added += self.sync_rule_blocks(&group, &service)?.0;
        }
        log::info!("file rules: {added} files put on the blacklist");
        self.db.conn()?.execute_batch("DROP TABLE rule_blocks_pending")?;
        Ok(())
    }

    /// Hashes on the blacklist by this group's file rules.
    fn rule_blocks_of(&self, group: &[(SiteId, String)], service: &str) -> Result<HashSet<String>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT sha256 FROM blocked_files WHERE source = 'rule' AND site = ?1 AND service = ?2 AND creator_id = ?3",
        )?;
        let mut out = HashSet::new();
        for (s, id) in group {
            out.extend(st.query_map(params![s.as_str(), service, id], |r| r.get::<_, String>(0))?.flatten());
        }
        Ok(out)
    }

    /// Bring the blacklist in line with the group's saved file rules: the
    /// files they skip (whose hash is known) go on it, files they no longer
    /// skip come off. Returns (added, removed).
    pub(crate) fn sync_rule_blocks(&self, group: &[(SiteId, String)], service: &str) -> Result<(usize, usize)> {
        let (s0, id0) = group.first().cloned().ok_or_else(|| Error::Other("no creator".into()))?;
        let rules = compile_all(&self.creator_filter(s0, service, &id0)?)?;
        let mut want: HashMap<String, RuleBlock> = HashMap::new();
        if rules.iter().any(|(r, _)| !r.keep && !r.pair) {
            for p in self.group_posts(group, service)? {
                for (f, v) in p.files.iter().zip(self.rule_verdicts(&rules, &p)) {
                    let Some(v) = v else { continue };
                    if v.keep || v.pair {
                        continue;
                    }
                    if let Some(h) = file_sha(f) {
                        want.entry(h).or_insert_with(|| RuleBlock {
                            name: f.name.clone(),
                            site: p.site,
                            creator_id: p.creator_id.clone(),
                            post_id: p.id.clone(),
                            url: f.url.clone(),
                        });
                    }
                }
            }
        }
        let have = self.rule_blocks_of(group, service)?;
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let mut removed = 0;
        for h in have.iter().filter(|h| !want.contains_key(*h)) {
            removed += tx.execute("DELETE FROM blocked_files WHERE sha256 = ?1 AND source = 'rule'", [h])?;
        }
        let mut added = 0;
        for (h, b) in want.iter().filter(|(h, _)| !have.contains(*h)) {
            added += tx.execute(
                "INSERT OR IGNORE INTO blocked_files
                   (sha256, name, site, service, creator_id, post_id, url, source, added_at, md5)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'rule', ?8,
                   (SELECT md5 FROM library_files WHERE sha256 = ?1 AND md5 IS NOT NULL LIMIT 1))",
                params![h, b.name, b.site.as_str(), service, b.creator_id, b.post_id, b.url, now()],
            )?;
        }
        tx.commit()?;
        Ok((added, removed))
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
    /// linked site) that `rules` (and the built-in skips, as given) leave
    /// out. They aren't added to the deleted-files list: the rules keep them
    /// out, and changing the rules lets them be downloaded again.
    pub fn delete_filtered_files(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        rules: &[FileRule],
        gifs: bool,
        redgifs: bool,
    ) -> Result<FilterResult> {
        let preview = self.filter_preview(site, service, creator_id, rules, gifs, redgifs)?;
        let conn = self.db.conn()?;
        let mut out = FilterResult::default();
        for (lib, size) in preview.disk_ids {
            let Some(dest) = conn
                .query_row("SELECT dest FROM library_files WHERE id = ?1", [lib], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
            else {
                continue;
            };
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
        log::info!("deleted {} files ({} bytes) skipped by the file rules", out.files, out.bytes);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(keep: bool, text: &str, twin: bool) -> FileRule {
        FileRule { keep, text: text.into(), regex: false, twin, merge: true, pair: false }
    }

    #[test]
    fn twins_inside_a_word() {
        let names = [
            "NagatoroNelson-4kA.mp4",
            "BeachNagatoro-ComboAFixed2.mp4",
            "BeachNagatoro-ComboBFixed2.mp4",
            "BeachNagatoro-Scene4A.mp4",
            "BeachNagatoro-Scene4B.mp4",
            "NagatorooNelson-4kB.mp4",
            "Solo-Scene9B.mp4",
        ];
        let re = |t: &str| FileRule { regex: true, ..rule(false, t, true) };
        let rules = compile_all(&[re("ComboB"), re(r"B\.mp4"), rule(false, "4kB", true)]).unwrap();
        let files: Vec<(&str, Option<&String>)> = names.iter().map(|n| (*n, None)).collect();
        let v = judge(&rules, &files);
        let got: Vec<Option<(usize, Option<String>, Option<String>)>> =
            v.into_iter().map(|v| v.map(|v| (v.rule, v.twin, v.twin_word))).collect();
        assert_eq!(got[0], None);
        assert_eq!(got[1], None);
        assert_eq!(got[2], Some((0, Some(names[1].to_string()), Some("A".to_string()))));
        assert_eq!(got[3], None);
        assert_eq!(got[4], Some((1, Some(names[3].to_string()), Some("A".to_string()))));
        // No "NagatorooNelson-4kA": the B file has no other version, and
        // neither has Solo-Scene9B (both kept).
        assert_eq!(got[5], None);
        assert_eq!(got[6], None);
    }

    fn run(rules: &[FileRule], names: &[&str]) -> Vec<Option<(usize, bool)>> {
        let rules = compile_all(rules).unwrap();
        let files: Vec<(&str, Option<&String>)> = names.iter().map(|n| (*n, None)).collect();
        judge(&rules, &files).into_iter().map(|v| v.map(|v| (v.rule, v.keep))).collect()
    }

    #[test]
    fn compiles_and_reports_bad_patterns() {
        assert!(compile(r"\bAlt\b").unwrap().is_match("Shion 047 Full Alt (4K) EVILBAKA.mp4"));
        assert!(compile("(unclosed").is_err());
        let bad = FileRule { regex: true, text: "(unclosed".into(), ..Default::default() };
        assert!(bad.compile().is_err());
    }

    #[test]
    fn words_match_whole_words_in_any_case() {
        let r = [rule(false, "alt", false)];
        assert_eq!(
            run(&r, &["Shion Alt (4K).mp4", "Shion_ALT.mp4", "Alternative.mp4", "Shion.mp4"]),
            vec![Some((0, false)), Some((0, false)), None, None]
        );
        // Brackets at the edge need no word boundary.
        assert_eq!(run(&[rule(false, "(1080)", false)], &["x(1080).mp4"]), vec![Some((0, false))]);
    }

    #[test]
    fn first_matching_line_decides() {
        let r = [rule(true, "alt full", false), rule(false, "alt", false)];
        assert_eq!(
            run(&r, &["Shion Alt Full.mp4", "Shion Alt.mp4"]),
            vec![Some((0, true)), Some((1, false))]
        );
    }

    #[test]
    fn twin_rules_need_the_other_version() {
        let r = [rule(false, "dark", true)];
        // A post with both versions: only the dark one goes.
        assert_eq!(run(&r, &["Elf_Girl_Dark.png", "Elf_Girl.png"]), vec![Some((0, false)), None]);
        // Only the dark version: it stays.
        assert_eq!(run(&r, &["Elf_Girl_Dark.png", "Orc.png"]), vec![None, None]);
        // The other version has a word of its own instead.
        let r = [rule(false, "black", true)];
        assert_eq!(
            run(&r, &["bellacomm_black_post.jpg", "bellacomm_white_post.jpg", "v1ckyblacked_post.jpg"]),
            vec![Some((0, false)), None, None]
        );
        assert_eq!(run(&r, &["solo_black_post.jpg", "other.jpg"]), vec![None, None]);
        // The same pair on two hosts: each black copy pairs with a white
        // one, never with the other black copy.
        let rules = compile_all(&[rule(false, "black", true)]).unwrap();
        let names = ["Scene (Black).mp4", "Scene (Black).mp4", "Scene (White).mp4", "Scene (White).mp4"];
        let files: Vec<(&str, Option<&String>)> = names.iter().map(|n| (*n, None)).collect();
        let v = judge(&rules, &files);
        for i in 0..2 {
            assert!(v[i].as_ref().unwrap().twin_at.is_some_and(|j| j >= 2), "{:?}", v[i]);
        }
        assert!(v[2].is_none() && v[3].is_none());
        // Two race versions, each named: the other line's word counts too.
        let r = [rule(false, "orc", true), rule(true, "human", false)];
        assert_eq!(
            run(&r, &["pinup orc.png", "pinup human.png", "orc sketch.png"]),
            vec![Some((0, false)), Some((1, true)), None]
        );
    }

    #[test]
    fn links_named_only_by_their_word_pair_up() {
        // Patreon 8998275 post 91231964: RedGifs links (made-up names)
        // whose text is just "(White)" or "(Black)".
        let rules = compile_all(&[rule(false, "black", true)]).unwrap();
        let (w, b) = ("(White)".to_string(), "(Black)".to_string());
        let files: Vec<(&str, Option<&String>)> = vec![
            ("PointlessYouthfulHorseshoecrab.mp4", Some(&w)),
            ("SnarlingLeafyAntelope.mp4", Some(&b)),
            ("SpanishFlusteredPhoenix.mp4", Some(&w)),
            ("UnacceptableFruitfulFlea.mp4", Some(&b)),
        ];
        let v = judge(&rules, &files);
        assert!(v[0].is_none() && v[2].is_none());
        assert_eq!(v[1].as_ref().unwrap().twin_at, Some(0));
        assert_eq!(v[3].as_ref().unwrap().twin_at, Some(2));
        assert_eq!(v[3].as_ref().unwrap().twin_word.as_deref(), Some("White"));
        // A lone "(Black)" link stays.
        let v = judge(&rules, &files[1..2]);
        assert!(v[0].is_none());
    }

    #[test]
    fn twins_pair_up_beside_full_and_loop_versions() {
        // Patreon 8998275 post 173995346: every scene in white and black,
        // and the bonus scene as a full cut and a loop on top.
        let names = [
            "preview.gif",
            "159 Widow (White).mp4", "159 Widow (Black).mp4",
            "159a Widow Standing-doggy (White).mp4", "159a Widow Standing-doggy (Black).mp4",
            "159b Widow Missionary (White).mp4", "159b Widow Missionary (Black).mp4",
            "159c Cowgirl-bj (White).mp4", "159c Cowgirl-bj (Black).mp4",
            "159d BJ (White).mp4", "159d BJ (Black).mp4",
            "159e Blowbang (Full)(White).mp4", "159e Blowbang (Full)(Black).mp4",
            "159e Blowbang (Loop)(White).mp4", "159e Blowbang (Loop)(Black).mp4",
        ];
        let rules = compile_all(&[rule(false, "black", true)]).unwrap();
        let files: Vec<(&str, Option<&String>)> = names.iter().map(|n| (*n, None)).collect();
        let v = judge(&rules, &files);
        for (i, name) in names.iter().enumerate() {
            if name.contains("Black") {
                let at = v[i].as_ref().and_then(|v| v.twin_at);
                assert_eq!(at, Some(i - 1), "{name} should pair with {}", names[i - 1]);
            } else {
                assert!(v[i].is_none(), "{name} should stay");
            }
        }
    }

    #[test]
    fn old_expressions_become_one_skip_line() {
        assert_eq!(
            parse_stored(r"(?i)\balt\b"),
            vec![FileRule { keep: false, text: r"(?i)\balt\b".into(), regex: true, twin: false, merge: true, pair: false }]
        );
        let stored = format!("{STORED}{}", serde_json::to_string(&[rule(true, "x", true)]).unwrap());
        assert_eq!(parse_stored(&stored), vec![rule(true, "x", true)]);
        assert!(parse_stored("").is_empty());
    }

    #[test]
    fn hit_offsets_are_characters() {
        let name = "ドール Alt.mp4";
        let v = judge(&compile_all(&[rule(false, "alt", false)]).unwrap(), &[(name, None)]);
        assert_eq!(v[0].as_ref().unwrap().hit, (4, 7));
    }
}
