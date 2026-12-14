//! Versions of the same post: creators often post one piece several times,
//! once per tier or quality ("Scene (HD)" and "Scene (SD)", "Pinup 2K" and
//! "Pinup 720p", "Comic MAX" and "Comic").
//!
//! A per-creator rule lists the markers that tell the versions apart, best
//! first. Posts whose titles are the same apart from a marker, published
//! within the rule's window of each other, are versions of one post: only
//! the best one is downloaded. A lower version is downloaded after all when
//! every better one has nothing to download or one of its files failed for
//! good (the same fallback as lower-quality videos).
//!
//! Matching is on words (letters and digits), ignoring case, brackets and
//! punctuation. The empty marker stands for titles with none of the others.
//! A rule belongs to the creator, so it applies on every linked site.
//!
//! Suggestions: the titles a creator already has (stored posts, nothing is
//! fetched) are compared to find markers, and the rules saved for other
//! creators are tried on them. "My creators" are checked in the background;
//! nothing is saved until the user approves.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::Emitter;

use crate::core::Core;
use crate::db::{json_col, now};
use crate::error::{Error, Result};
use crate::sites::{Post, SiteId};

/// Versions are looked for within this many hours of each other, unless the
/// rule says otherwise (higher tiers often get a post a day or two early).
pub const DEFAULT_WINDOW_HOURS: i64 = 168;

/// Start of the skip reason of a lower version's files.
pub const LOWER_VERSION: &str = "a better version of this post is downloaded instead:";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionRule {
    /// Best first. "" stands for titles with none of the other markers.
    pub markers: Vec<String>,
    #[serde(default = "default_window")]
    pub window_hours: i64,
    /// joined[i]: marker i is the same tier as the one above it (both are
    /// downloaded). Missing entries are false.
    #[serde(default)]
    pub joined: Vec<bool>,
    /// Also look for the markers in the post's description ("Tier 2
    /// Release" under a title without one). Needs each post's full text,
    /// read in the background.
    #[serde(default)]
    pub in_text: bool,
}

fn default_window() -> i64 {
    DEFAULT_WINDOW_HOURS
}

impl VersionRule {
    /// Markers trimmed, without duplicates (ignoring case and punctuation);
    /// an error when fewer than two are left.
    pub fn cleaned(&self) -> Result<VersionRule> {
        let mut seen = HashSet::new();
        let mut markers = Vec::new();
        let mut joined = Vec::new();
        for (i, m) in self.markers.iter().enumerate() {
            let m = m.trim();
            let key = tokens(m).join(" ");
            if !m.is_empty() && key.is_empty() {
                return Err(Error::other(format!(
                    "\"{m}\" has no letters or digits to look for"
                )));
            }
            if seen.insert(key) {
                joined.push(!markers.is_empty() && self.joined.get(i).copied().unwrap_or(false));
                markers.push(m.to_string());
            }
        }
        if !joined.contains(&true) {
            joined.clear();
        }
        if markers.len() < 2 {
            return Err(Error::other("A rule needs at least two versions to choose between"));
        }
        let tiers = joined.iter().filter(|j| !**j).count().max(1);
        if tiers < 2 && markers.len() >= 2 && joined.len() == markers.len() {
            return Err(Error::other("Every marker is in the same tier, so nothing would be skipped"));
        }
        Ok(VersionRule {
            markers,
            window_hours: self.window_hours.clamp(1, 24 * 60),
            joined,
            in_text: self.in_text,
        })
    }

    /// The same markers and tiers, ignoring case and punctuation.
    fn key(&self) -> String {
        let mut out = String::new();
        for (i, m) in self.markers.iter().enumerate() {
            if i > 0 {
                out.push_str(if self.joined.get(i).copied().unwrap_or(false) { " = " } else { " > " });
            }
            out.push_str(&tokens(m).join(" "));
        }
        if self.in_text {
            out.push_str(" +text");
        }
        out
    }
}

fn parse_joined(j: Option<String>) -> Vec<bool> {
    j.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default()
}

/// Lowercase words of a title.
pub fn tokens(s: &str) -> Vec<String> {
    words(s).into_iter().map(|w| w.to_lowercase()).collect()
}

/// Words of a title as written.
fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// A rule ready to classify titles.
pub struct Matcher {
    markers: Vec<Vec<String>>,
    /// Tier of each marker (markers joined to the one above share it).
    tier: Vec<usize>,
    unmarked: Option<usize>,
    pub window: i64,
    /// Markers are looked for in the description too.
    in_text: bool,
    /// Post id → the start of its description (words), for posts whose full
    /// text is stored. A post missing here has no known description.
    texts: HashMap<String, Vec<String>>,
}

/// How much of a description is searched for a marker (the tier line is
/// near the top; later mentions are often about other posts).
const TEXT_WORDS: usize = 60;

impl Matcher {
    pub fn new(rule: &VersionRule) -> Self {
        let markers: Vec<Vec<String>> = rule.markers.iter().map(|m| tokens(m)).collect();
        let unmarked = markers.iter().position(|m| m.is_empty());
        let mut tier = Vec::with_capacity(markers.len());
        for i in 0..markers.len() {
            let joined = i > 0 && rule.joined.get(i).copied().unwrap_or(false);
            tier.push(match (i, joined) {
                (0, _) => 0,
                (_, true) => tier[i - 1],
                _ => tier[i - 1] + 1,
            });
        }
        Matcher {
            markers,
            tier,
            unmarked,
            window: rule.window_hours.max(1) * 3600,
            in_text: rule.in_text,
            texts: HashMap::new(),
        }
    }

    /// The rule with the posts' descriptions (post id → full text).
    pub fn with_texts(rule: &VersionRule, texts: HashMap<String, String>) -> Self {
        let mut m = Self::new(rule);
        if m.in_text {
            m.texts = texts
                .into_iter()
                .map(|(id, t)| (id, tokens(&t).into_iter().take(TEXT_WORDS).collect()))
                .collect();
        }
        m
    }

    /// (rank, the title without its marker) for a post the rule covers;
    /// the rank is the marker's tier.
    pub fn classify(&self, id: &str, title: &str) -> Option<(usize, String)> {
        self.find_post(id, title).map(|(i, base)| (self.tier[i], base))
    }

    /// Which marker a post has (its index in the rule).
    pub fn marker_of(&self, id: &str, title: &str) -> Option<usize> {
        self.find_post(id, title).map(|x| x.0)
    }

    /// The title's marker; with `in_text`, failing that the first marker in
    /// the description (the title is then the post's name as a whole). A
    /// post whose description isn't known yet isn't classified.
    fn find_post(&self, id: &str, title: &str) -> Option<(usize, String)> {
        if !self.in_text {
            return self.find(title);
        }
        if let Some(found) = self.find(title).filter(|(i, _)| !self.markers[*i].is_empty()) {
            return Some(found);
        }
        let text = self.texts.get(id)?;
        let t = tokens(title);
        if t.is_empty() {
            return None;
        }
        // Earliest marker in the text; the longest one where several start.
        let mut best: Option<(usize, usize, usize)> = None;
        for (rank, m) in self.markers.iter().enumerate() {
            if m.is_empty() || m.len() > text.len() {
                continue;
            }
            if let Some(start) = (0..=text.len() - m.len()).find(|&i| text[i..i + m.len()] == m[..]) {
                if best.is_none_or(|(_, s, len)| start < s || (start == s && m.len() > len)) {
                    best = Some((rank, start, m.len()));
                }
            }
        }
        match best {
            Some((rank, _, _)) => Some((rank, t.join(" "))),
            None => Some((self.unmarked?, t.join(" "))),
        }
    }

    /// (marker index, the title without the marker). The longest marker
    /// found wins ("without watermark" over "watermark"); its last
    /// occurrence is the one taken out.
    fn find(&self, title: &str) -> Option<(usize, String)> {
        let t = tokens(title);
        let mut best: Option<(usize, usize, usize)> = None;
        for (rank, m) in self.markers.iter().enumerate() {
            if m.is_empty() || m.len() > t.len() {
                continue;
            }
            let found = (0..=t.len() - m.len()).rev().find(|&i| t[i..i + m.len()] == m[..]);
            if let Some(start) = found {
                if best.is_none_or(|(_, _, len)| m.len() > len) {
                    best = Some((rank, start, m.len()));
                }
            }
        }
        match best {
            Some((rank, start, len)) => {
                let base: Vec<&str> = t[..start]
                    .iter()
                    .chain(&t[start + len..])
                    .map(String::as_str)
                    .collect();
                (!base.is_empty()).then(|| (rank, base.join(" ")))
            }
            None => {
                let rank = self.unmarked?;
                (!t.is_empty()).then(|| (rank, t.join(" ")))
            }
        }
    }
}

/// A post as the rule sees it.
#[derive(Debug, Clone)]
struct Item {
    id: String,
    title: String,
    published: i64,
}

/// Whether two titles without their markers are the same post. Equal, or
/// one is the other with words added ("Obsessed HMV" and "Obsessed HMV
/// 60FPS Version Out Now"), as long as the shorter one has two words or
/// more (so a lone "Sketch" isn't matched to everything).
pub fn same_base(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (x, y): (Vec<&str>, Vec<&str>) = (a.split(' ').collect(), b.split(' ').collect());
    let (short, long) = if x.len() <= y.len() { (x, y) } else { (y, x) };
    if short.len() < 2 {
        return false;
    }
    let mut it = long.iter();
    short.iter().all(|w| it.any(|v| v == w))
}

/// Classified items sorted by date: (index, rank, base).
fn classified(m: &Matcher, items: &[Item]) -> Vec<(usize, usize, String)> {
    let mut out: Vec<(usize, usize, String)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| m.classify(&it.id, &it.title).map(|(r, b)| (i, r, b)))
        .collect();
    out.sort_by_key(|x| items[x.0].published);
    out
}

/// Pairs of the same post's versions within the window: (a, b) as
/// positions in `c`.
fn version_pairs(m: &Matcher, items: &[Item], c: &[(usize, usize, String)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for x in 0..c.len() {
        for y in x + 1..c.len() {
            if items[c[y].0].published - items[c[x].0].published > m.window {
                break;
            }
            if same_base(&c[x].2, &c[y].2) {
                out.push((x, y));
            }
        }
    }
    out
}

/// Posts of `items` with a better version among them (pairwise: a better
/// ranked post with the same title within the window), as index → the
/// better ones' indexes, best first.
fn lower_versions(m: &Matcher, items: &[Item]) -> HashMap<usize, Vec<usize>> {
    let c = classified(m, items);
    let mut out: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
    for (x, y) in version_pairs(m, items, &c) {
        let (a, b) = (&c[x], &c[y]);
        if a.1 < b.1 {
            out.entry(b.0).or_default().push((a.1, a.0));
        } else if b.1 < a.1 {
            out.entry(a.0).or_default().push((b.1, b.0));
        }
    }
    out.into_iter()
        .map(|(k, mut v)| {
            v.sort();
            (k, v.into_iter().map(|x| x.1).collect())
        })
        .collect()
}

/// Groups of versions: posts of the same title linked within the window,
/// with at least two different ranks. Each group best first, as (index,
/// rank).
fn version_groups(m: &Matcher, items: &[Item]) -> Vec<Vec<(usize, usize)>> {
    let c = classified(m, items);
    let mut parent: Vec<usize> = (0..c.len()).collect();
    fn root(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    for (x, y) in version_pairs(m, items, &c) {
        let (rx, ry) = (root(&mut parent, x), root(&mut parent, y));
        if rx != ry {
            parent[ry] = rx;
        }
    }
    let mut comps: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
    for x in 0..c.len() {
        let r = root(&mut parent, x);
        comps.entry(r).or_default().push((c[x].0, c[x].1));
    }
    let mut groups: Vec<Vec<(usize, usize)>> = comps
        .into_values()
        .filter(|g| g.iter().map(|x| x.1).collect::<HashSet<_>>().len() > 1)
        .map(|mut g| {
            g.sort_by_key(|&(i, r)| (r, std::cmp::Reverse(items[i].published)));
            g
        })
        .collect();
    // Newest first.
    groups.sort_by_key(|g| {
        std::cmp::Reverse(g.iter().map(|&(i, _)| items[i].published).max().unwrap_or(0))
    });
    groups
}

// ---- finding markers ------------------------------------------------------------

/// How good a marker sounds, for ordering found markers (higher is better).
fn marker_score(marker: &str) -> i64 {
    let t = tokens(marker);
    if t.is_empty() {
        return 600; // the plain title: between HD and SD
    }
    let joined = t.join(" ");
    const BEST: &[&str] = &[
        "without watermark",
        "no watermark",
        "nowatermark",
        "without watermarks",
        "no watermarks",
        "uncensored",
        "uncen",
        "max",
        "maximum",
        "ultimate",
        "lossless",
        "raw",
        "original",
        "source",
        "full",
        "hq",
        "high quality",
        "premium",
        "vip",
    ];
    const WORST: &[&str] = &[
        "preview",
        "sample",
        "teaser",
        "censored",
        "watermark",
        "watermarked",
        "lite",
        "low",
        "lq",
        "low quality",
        "image",
        "images",
        "img",
        "pic",
        "pics",
        "picture",
        "jpg",
        "png",
        "gif",
        "short",
        "free",
        "public",
        "sfw",
    ];
    if let Some(i) = BEST.iter().position(|b| *b == joined) {
        return 10_000 - i as i64;
    }
    if let Some(i) = WORST.iter().position(|b| *b == joined) {
        return 100 - i as i64;
    }
    if let Some((h, _, _)) = crate::variants::resolution(&format!("x {joined} x.mp4")) {
        return h as i64;
    }
    if t.iter().any(|w| BEST.contains(&w.as_str())) {
        return 5_000;
    }
    if t.iter().any(|w| WORST.contains(&w.as_str())) {
        return 200;
    }
    600
}

/// Looks like a resolution (a number that isn't a part or episode).
fn resolution_word(w: &str) -> bool {
    crate::variants::resolution(&format!("x {w} x.mp4")).is_some()
}

/// Whether two differing parts of otherwise equal titles could be version
/// markers rather than, say, part numbers or dates.
fn plausible_marker(seg: &[String]) -> bool {
    seg.len() <= 4
        && seg
            .iter()
            .all(|w| !w.chars().all(|c| c.is_ascii_digit()) || resolution_word(w))
        // "part 2" vs "part 3", "vol 1" vs "vol 2", "ep 4" …
        && !seg.iter().any(|w| w.chars().any(|c| c.is_ascii_digit()) && !resolution_word(w))
}

/// Markers that tell versions apart in these titles, best first (by how
/// they sound, then by an existing rule's order), or None when nothing
/// recurs. `known` are rules saved for other creators.
fn detect(items: &[Item], known: &[VersionRule]) -> Option<VersionRule> {
    const WINDOW: i64 = DEFAULT_WINDOW_HOURS * 3600;
    // Titles that may share a post's name and differ only by markers.
    const MAX_ALIKE: usize = 8;
    let mut sorted: Vec<(i64, Vec<String>, Vec<String>)> = items
        .iter()
        .map(|it| {
            let w = words(&it.title);
            (it.published, w.iter().map(|x| x.to_lowercase()).collect::<Vec<_>>(), w)
        })
        .filter(|(_, t, _)| !t.is_empty())
        .collect();
    sorted.sort_by_key(|x| x.0);
    // marker (lowercase) → (as written, posts it marks)
    let mut found: HashMap<String, (String, HashSet<usize>)> = HashMap::new();
    // (start, end) a pair shares → how many titles have that start and end
    let mut shapes: HashMap<(Vec<String>, Vec<String>), usize> = HashMap::new();
    // pair of markers → the titles (without them) they were seen on
    let mut edges: HashMap<(String, String), HashSet<String>> = HashMap::new();
    for i in 0..sorted.len() {
        for j in i + 1..sorted.len() {
            if sorted[j].0 - sorted[i].0 > WINDOW {
                break;
            }
            let (a, b) = (&sorted[i].1, &sorted[j].1);
            if a == b {
                continue;
            }
            let p = a.iter().zip(b).take_while(|(x, y)| x == y).count();
            let max_s = a.len().min(b.len()) - p;
            let s = a.iter()
                .rev()
                .zip(b.iter().rev())
                .take(max_s)
                .take_while(|(x, y)| x == y)
                .count();
            if p + s == 0 {
                continue;
            }
            let (ma, mb) = (&a[p..a.len() - s], &b[p..b.len() - s]);
            // The shared part must be the bulk of the title.
            if (p + s) * 2 < ma.len().max(mb.len()) || !plausible_marker(ma) || !plausible_marker(mb) {
                continue;
            }
            // The shared part must name one post: when many titles have
            // it ("… for G8F", "… Morphs for G8F"), it's the creator's
            // boilerplate and the differing words are the subjects.
            let shape = (a[..p].to_vec(), a[a.len() - s..].to_vec());
            let alike = *shapes.entry(shape).or_insert_with_key(|(pre, suf)| {
                sorted
                    .iter()
                    .filter(|(_, t, _)| {
                        t.len() >= pre.len() + suf.len() && t.starts_with(pre) && t.ends_with(suf)
                    })
                    .count()
            });
            if alike > MAX_ALIKE {
                continue;
            }
            let (ka, kb) = (ma.join(" "), mb.join(" "));
            let wa = sorted[i].2[p..a.len() - s].join(" ");
            let wb = sorted[j].2[p..b.len() - s].join(" ");
            found.entry(ka.clone()).or_insert_with(|| (wa, HashSet::new())).1.insert(i);
            found.entry(kb.clone()).or_insert_with(|| (wb, HashSet::new())).1.insert(j);
            let base = a[..p].iter().chain(&a[a.len() - s..]).cloned().collect::<Vec<_>>().join(" ");
            let e = if ka < kb { (ka, kb) } else { (kb, ka) };
            edges.entry(e).or_default().insert(base);
        }
    }
    // Pairs seen on at least two different titles ("Beach (HD)"/"Beach (SD)"
    // and "Gym (HD)"/"Gym (SD)"; not "Request: Ann"/"Request: Bea"), joined
    // into the biggest set of markers.
    let strong: Vec<(&(String, String), usize)> = edges
        .iter()
        .map(|(e, bases)| (e, bases.len()))
        .filter(|(_, n)| *n >= 2)
        .collect();
    if strong.is_empty() {
        return None;
    }
    let mut comp: HashMap<String, usize> = HashMap::new();
    let mut next = 0;
    for ((a, b), _) in &strong {
        let ca = comp.get(a).copied();
        let cb = comp.get(b).copied();
        match (ca, cb) {
            (None, None) => {
                comp.insert(a.clone(), next);
                comp.insert(b.clone(), next);
                next += 1;
            }
            (Some(c), None) => {
                comp.insert(b.clone(), c);
            }
            (None, Some(c)) => {
                comp.insert(a.clone(), c);
            }
            (Some(x), Some(y)) if x != y => {
                for v in comp.values_mut() {
                    if *v == y {
                        *v = x;
                    }
                }
            }
            _ => {}
        }
    }
    // The set with markers that sound like versions (resolutions, "MAX",
    // "preview"…) beats one of, say, two names that also differ; then the
    // one seen most.
    let mut weight: HashMap<usize, (usize, usize)> = HashMap::new();
    for ((a, _), n) in &strong {
        weight.entry(comp[a]).or_default().1 += *n;
    }
    for (k, c) in &comp {
        let known_word = !k.is_empty()
            && (marker_score(k) != 600
                || known.iter().any(|r| r.markers.iter().any(|m| tokens(m).join(" ") == *k)));
        if known_word {
            if let Some(w) = weight.get_mut(c) {
                w.0 += 1;
            }
        }
    }
    let best = weight.iter().max_by_key(|(c, w)| (**w, std::cmp::Reverse(**c)))?.0;
    let mut markers: Vec<String> = comp
        .iter()
        .filter(|(_, c)| *c == best)
        .map(|(k, _)| k.clone())
        .collect();
    markers.sort();
    // Best sounding first.
    let mut scored: Vec<(String, i64)> = markers
        .iter()
        .map(|k| (k.clone(), marker_score(k)))
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    // An existing rule with the most of these markers decides their order.
    let pos_in = |rule: &VersionRule, k: &str| {
        rule.markers.iter().position(|m| tokens(m).join(" ") == k)
    };
    if let Some(rule) = known
        .iter()
        .map(|r| (r, scored.iter().filter(|(k, _)| pos_in(r, k).is_some()).count()))
        .filter(|(_, n)| *n >= 2)
        .max_by_key(|(_, n)| *n)
        .map(|(r, _)| r)
    {
        let slots: Vec<usize> = scored
            .iter()
            .enumerate()
            .filter(|(_, (k, _))| pos_in(rule, k).is_some())
            .map(|(i, _)| i)
            .collect();
        let mut theirs: Vec<(String, i64)> =
            slots.iter().map(|&i| scored[i].clone()).collect();
        theirs.sort_by_key(|(k, _)| pos_in(rule, k));
        for (slot, item) in slots.into_iter().zip(theirs) {
            scored[slot] = item;
        }
    }
    let markers: Vec<String> = scored
        .into_iter()
        .map(|(k, _)| found.get(&k).map(|f| f.0.clone()).unwrap_or(k))
        .collect();
    (markers.len() >= 2).then_some(VersionRule {
        markers,
        window_hours: DEFAULT_WINDOW_HOURS,
        joined: Vec::new(),
        in_text: false,
    })
}

/// Rules worth trying on any creator.
fn presets() -> Vec<VersionRule> {
    [
        vec!["HD", "SD"],
        vec!["4K", "1440p", "1080p", "720p", "480p"],
        vec!["without watermark", "watermark"],
    ]
    .into_iter()
    .map(|m| VersionRule {
        markers: m.into_iter().map(String::from).collect(),
        window_hours: DEFAULT_WINDOW_HOURS,
        joined: Vec::new(),
        in_text: false,
    })
    .collect()
}

/// The best usable version better than `rank` among `near`: (id, title).
fn better_among(
    core: &Core,
    m: &Matcher,
    id: &str,
    rank: usize,
    base: &str,
    near: &[Post],
    failed: &HashSet<String>,
) -> Option<(String, String)> {
    near.iter()
        .filter(|q| q.id != id)
        .filter_map(|q| {
            let (r, b) = m.classify(&q.id, &q.title)?;
            (r < rank && same_base(&b, base) && core.usable(q, failed)).then_some((r, q))
        })
        .min_by_key(|(r, _)| *r)
        .map(|(_, q)| (q.id.clone(), crate::paths::post_title(q)))
}

// ---- what the UI gets -------------------------------------------------------------

/// A post that isn't downloaded because a better version is.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LowerVersion {
    pub post_id: String,
    pub better_id: String,
    pub better_title: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackFallback {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub post_id: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionPost {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub post_id: String,
    pub title: String,
    pub published: i64,
    pub rank: usize,
    /// The marker the title has, as written in the rule.
    pub marker: String,
    /// Downloaded (the best one available), else skipped.
    pub kept: bool,
    /// Why a better version isn't used (when this one is kept over it).
    pub note: Option<String>,
    pub files: usize,
    pub thumb_url: Option<String>,
    pub thumbhash: Option<String>,
    pub on_disk: usize,
    pub on_disk_bytes: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionPreview {
    /// The newest groups (the first few hundred), each best first.
    pub groups: Vec<Vec<VersionPost>>,
    pub group_count: usize,
    pub skip_posts: usize,
    pub skip_files: usize,
    /// Files of skipped versions already on disk whose better version is
    /// on disk too (what "delete" removes).
    pub on_disk: usize,
    pub on_disk_bytes: i64,
    pub posts_scanned: usize,
    pub posts_on_site: Option<i64>,
    pub sites: Vec<SiteId>,
    /// Posts whose description isn't stored yet (rules that look there):
    /// they're left alone until it is.
    pub without_text: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Example {
    /// Titles, best first, with their rank.
    pub titles: Vec<(String, usize)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Suggestion {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub name: String,
    pub avatar_url: Option<String>,
    pub rule: VersionRule,
    /// "reused" (a rule saved for another creator), "detected" (found in
    /// this creator's titles) or "preset".
    pub source: String,
    pub groups: usize,
    pub skips: usize,
    pub examples: Vec<Example>,
    pub checked_at: i64,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct VersionResult {
    pub posts: usize,
    pub files: usize,
    pub bytes: i64,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CheckResult {
    pub checked: usize,
    pub found: usize,
}

const MAX_GROUPS: usize = 300;

/// Changes when finding markers changes, so stored suggestions are redone.
const DETECT_VERSION: &str = "3";

/// Rows of `version_suggestions`.
const NEW: &str = "new";
const NONE: &str = "none";
const DISMISSED: &str = "dismissed";
const APPLIED: &str = "applied";

impl Core {
    /// The creator's version rule: its own, or one set on a linked site.
    pub fn version_rule(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<Option<VersionRule>> {
        let group = self.creator_group(site, service, creator_id)?;
        let conn = self.db.conn()?;
        for (s, id) in group {
            let row: Option<(String, i64, Option<String>, i64)> = conn
                .query_row(
                    "SELECT markers, window_hours, joined, in_text FROM version_rules
                     WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                    params![s.as_str(), service, id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            if let Some((markers, window_hours, joined, in_text)) = row {
                if let Ok(markers) = serde_json::from_str(&markers) {
                    return Ok(Some(VersionRule {
                        markers,
                        window_hours,
                        joined: parse_joined(joined),
                        in_text: in_text != 0,
                    }));
                }
            }
        }
        Ok(None)
    }

    /// Rules saved for any creator, each once.
    fn known_rules(&self) -> Result<Vec<VersionRule>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT markers, window_hours, joined, in_text FROM version_rules ORDER BY updated_at DESC",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for (m, w, j, t) in rows.flatten() {
            let Ok(markers) = serde_json::from_str::<Vec<String>>(&m) else {
                continue;
            };
            let r = VersionRule {
                markers,
                window_hours: w,
                joined: parse_joined(j),
                in_text: t != 0,
            };
            if seen.insert(r.key()) {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// Stored posts of the creator group in `[from, to]` (by date), as
    /// (site, post), each post id once.
    fn group_posts_between(
        &self,
        group: &[(SiteId, String)],
        service: &str,
        from: i64,
        to: i64,
    ) -> Result<Vec<Post>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT data FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3
               AND published BETWEEN ?4 AND ?5",
        )?;
        let mut out: Vec<Post> = Vec::new();
        for (s, id) in group {
            let rows = st.query_map(params![s.as_str(), service, id, from, to], |r| {
                json_col::<Post>(r.get(0)?)
            })?;
            for p in rows.flatten() {
                let p = self.with_cached_extras(&conn, p);
                match out.iter_mut().find(|q| q.id == p.id) {
                    Some(q) if q.files.len() < p.files.len() => *q = p,
                    Some(_) => {}
                    None => out.push(p),
                }
            }
        }
        Ok(out)
    }

    /// The rule ready to use on the group's posts: with their descriptions
    /// (posts published in `range`, or all) when the rule looks there.
    fn matcher(
        &self,
        rule: &VersionRule,
        group: &[(SiteId, String)],
        service: &str,
        range: Option<(i64, i64)>,
    ) -> Result<Matcher> {
        if !rule.in_text {
            return Ok(Matcher::new(rule));
        }
        let (from, to) = range.unwrap_or((i64::MIN, i64::MAX));
        let conn = self.db.conn()?;
        // Full texts only: a post's own page, or Pawchive's list (which has
        // the whole text).
        let mut st = conn.prepare_cached(
            "SELECT id, COALESCE(json_extract(data, '$.text'), '') FROM posts
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND published BETWEEN ?4 AND ?5
               AND (has_detail = 1 OR site = 'pawchive')",
        )?;
        let mut texts = HashMap::new();
        for (s, id) in group {
            for row in st.query_map(params![s.as_str(), service, id, from, to], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })? {
                let (pid, text) = row?;
                texts.entry(pid).or_insert(text);
            }
        }
        Ok(Matcher::with_texts(rule, texts))
    }

    /// Posts of the group whose description isn't stored yet (for rules
    /// that look there).
    pub fn posts_without_text(&self, group: &[(SiteId, String)], service: &str) -> Result<usize> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT id, has_detail = 1 OR site = 'pawchive' FROM posts
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
        )?;
        let mut all = HashSet::new();
        let mut known = HashSet::new();
        for (s, id) in group {
            for row in st.query_map(params![s.as_str(), service, id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?))
            })? {
                let (pid, full) = row?;
                if full {
                    known.insert(pid.clone());
                }
                all.insert(pid);
            }
        }
        Ok(all.difference(&known).count())
    }

    /// Creators with a rule that looks in descriptions (one site each).
    pub fn text_rule_creators(&self) -> Result<Vec<(SiteId, String, String)>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached("SELECT site, service, creator_id FROM version_rules WHERE in_text = 1")?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
            .filter_map(|r| r.ok())
            .filter_map(|(s, sv, id)| Some((SiteId::parse(&s).ok()?, sv, id)))
            .collect();
        Ok(rows)
    }

    /// Post ids of the group with a file that failed for good.
    fn failed_posts(&self, group: &[(SiteId, String)], service: &str) -> Result<HashSet<String>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT DISTINCT post_id, url FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3
               AND status = 'failed' AND revision IS NULL AND quality IS NULL",
        )?;
        let disabled = self.settings().disabled_sources;
        let mut out = HashSet::new();
        for (s, id) in group {
            for row in st.query_map(params![s.as_str(), service, id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })? {
                let (post_id, url) = row?;
                if !disabled.contains(&crate::sources::source_of(&url, s.as_str())) {
                    out.insert(post_id);
                }
            }
        }
        Ok(out)
    }

    /// Whether a better version can stand in: it has something to download
    /// (or may have: a site's list can leave files out that the post's own
    /// page has) and none of its files failed for good.
    fn usable(&self, p: &Post, failed: &HashSet<String>) -> bool {
        let links = crate::external::post_links(p);
        let something =
            !p.files.is_empty() || !links.is_empty() || p.unlisted_files > 0 || !p.is_detail;
        something
            && (links.is_empty() || !self.external_share_unavailable(p))
            && (!failed.contains(&p.id)
                || self
                    .library_says_complete(p.site, &p.service, &p.creator_id, &p.id)
                    .unwrap_or(false))
    }

    fn external_share_unavailable(&self, post: &Post) -> bool {
        self.db.conn().ok().is_some_and(|conn| {
            Self::external_attachments_on(&conn, post, &self.settings())
                .is_ok_and(|out| out.unavailable)
        })
    }

    /// The better version of `post` that is downloaded instead, if the
    /// creator has a rule and one is stored: (post id, title).
    pub fn better_version(&self, post: &Post) -> Option<(String, String)> {
        let rule = self
            .version_rule(post.site, &post.service, &post.creator_id)
            .ok()
            .flatten()?;
        let group = self
            .creator_group(post.site, &post.service, &post.creator_id)
            .ok()?;
        let window = rule.window_hours.max(1) * 3600;
        let m = self
            .matcher(&rule, &group, &post.service, Some((post.published - window, post.published + window)))
            .ok()?;
        let (rank, base) = m.classify(&post.id, &post.title)?;
        if rank == 0 {
            return None;
        }
        let near = self
            .group_posts_between(
                &group,
                &post.service,
                post.published - m.window,
                post.published + m.window,
            )
            .ok()?;
        let failed = self.failed_posts(&group, &post.service).ok()?;
        better_among(self, &m, &post.id, rank, &base, &near, &failed)
    }

    /// Which of these posts (ids of the creator on `site`) are lower
    /// versions, with the better version downloaded instead: for the
    /// creator page's cards. Empty when the creator has no rule.
    pub fn lower_versions_among(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_ids: &[String],
    ) -> Result<Vec<LowerVersion>> {
        let Some(rule) = self.version_rule(site, service, creator_id)? else {
            return Ok(Vec::new());
        };
        let group = self.creator_group(site, service, creator_id)?;
        let m = self.matcher(&rule, &group, service, None)?;
        // The asked-for posts, as stored (any of the creator's sites).
        let mut wanted: Vec<(String, String, i64)> = Vec::new();
        {
            let conn = self.db.conn()?;
            let mut st = conn.prepare_cached(
                "SELECT COALESCE(title, ''), published FROM posts
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND id = ?4",
            )?;
            for id in post_ids {
                let mut row = None;
                for (s, cid) in &group {
                    row = st
                        .query_row(params![s.as_str(), service, cid, id], |r| {
                            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                        })
                        .optional()?;
                    if row.is_some() {
                        break;
                    }
                }
                if let Some((title, published)) = row {
                    wanted.push((id.clone(), title, published));
                }
            }
        }
        let ranked: Vec<(&String, usize, String, i64)> = wanted
            .iter()
            .filter_map(|(id, title, published)| {
                let (rank, base) = m.classify(id, title)?;
                (rank > 0).then(|| (id, rank, base, *published))
            })
            .collect();
        if ranked.is_empty() {
            return Ok(Vec::new());
        }
        let from = ranked.iter().map(|x| x.3).min().unwrap_or(0) - m.window;
        let to = ranked.iter().map(|x| x.3).max().unwrap_or(0) + m.window;
        let near = self.group_posts_between(&group, service, from, to)?;
        let failed = self.failed_posts(&group, service)?;
        Ok(ranked
            .into_iter()
            .filter_map(|(id, rank, base, published)| {
                let close: Vec<Post> = near
                    .iter()
                    .filter(|q| (q.published - published).abs() <= m.window)
                    .cloned()
                    .collect();
                let (better_id, better_title) = better_among(self, &m, id, rank, &base, &close, &failed)?;
                Some(LowerVersion {
                    post_id: id.clone(),
                    better_id,
                    better_title,
                })
            })
            .collect())
    }

    /// Skip entries for a lower version's files.
    pub fn lower_version_skips(&self, post: &Post) -> Vec<crate::variants::SkippedFile> {
        let Some((_, title)) = self.better_version(post) else {
            return Vec::new();
        };
        post.files
            .iter()
            .map(|f| crate::variants::SkippedFile {
                url: f.url.clone(),
                reason: format!("{LOWER_VERSION} “{title}”"),
                twin: None,
            })
            .collect()
    }

    /// What `rule` would do with the creator's stored posts (every linked
    /// site).
    pub fn version_preview(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        rule: &VersionRule,
    ) -> Result<VersionPreview> {
        let rule = rule.cleaned()?;
        let group = self.creator_group(site, service, creator_id)?;
        let m = self.matcher(&rule, &group, service, None)?;
        let mut posts = self.group_posts(&group, service)?;
        // One per post id (the copy with the most files).
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut uniq: Vec<Post> = Vec::new();
        for p in posts.drain(..) {
            match seen.get(&p.id) {
                Some(&i) if uniq[i].files.len() < p.files.len() => uniq[i] = p,
                Some(_) => {}
                None => {
                    seen.insert(p.id.clone(), uniq.len());
                    uniq.push(p);
                }
            }
        }
        let items: Vec<Item> = uniq
            .iter()
            .map(|p| Item {
                id: p.id.clone(),
                title: p.title.clone(),
                published: p.published,
            })
            .collect();
        let failed = self.failed_posts(&group, service)?;
        let lower = lower_versions(&m, &items);
        // Skipped unless no better version is usable.
        let skipped = |i: usize| {
            lower
                .get(&i)
                .is_some_and(|b| b.iter().any(|&j| self.usable(&uniq[j], &failed)))
        };
        let disk = self.on_disk_by_post(&group, service)?;
        let groups = version_groups(&m, &items);
        let mut out = VersionPreview {
            groups: Vec::new(),
            group_count: groups.len(),
            skip_posts: 0,
            skip_files: 0,
            on_disk: 0,
            on_disk_bytes: 0,
            posts_scanned: uniq.len(),
            posts_on_site: self.posts_on_site(&group, service),
            sites: group.iter().map(|g| g.0).collect(),
            without_text: if rule.in_text { self.posts_without_text(&group, service)? } else { 0 },
        };
        for i in 0..uniq.len() {
            if skipped(i) {
                out.skip_posts += 1;
                out.skip_files += uniq[i].files.len();
                let better_on_disk = lower[&i]
                    .iter()
                    .any(|&j| disk.get(&uniq[j].id).is_some_and(|d| d.0 > 0));
                if better_on_disk {
                    if let Some(d) = disk.get(&uniq[i].id) {
                        out.on_disk += d.0;
                        out.on_disk_bytes += d.1;
                    }
                }
            }
        }
        for g in groups.into_iter().take(MAX_GROUPS) {
            let list = g
                .into_iter()
                .map(|(i, rank)| {
                    let p = &uniq[i];
                    let kept = !skipped(i);
                    let note = (kept && lower.contains_key(&i)).then(|| {
                        "The better version has nothing to download or a file that failed, so this one is downloaded".to_string()
                    });
                    let thumb = p.files.iter().find(|f| f.thumb_url.is_some());
                    let d = disk.get(&p.id).copied().unwrap_or((0, 0));
                    VersionPost {
                        site: p.site,
                        service: p.service.clone(),
                        creator_id: p.creator_id.clone(),
                        post_id: p.id.clone(),
                        title: crate::paths::post_title(p),
                        published: p.published,
                        rank,
                        marker: m
                            .marker_of(&p.id, &p.title)
                            .map(|i| rule.markers[i].clone())
                            .unwrap_or_default(),
                        kept,
                        note,
                        files: p.files.len(),
                        thumb_url: thumb
                            .and_then(|f| f.thumb_url.clone())
                            .or_else(|| p.cover_url.clone()),
                        thumbhash: thumb.and_then(|f| f.thumbhash.clone()),
                        on_disk: d.0,
                        on_disk_bytes: d.1,
                    }
                })
                .collect();
            out.groups.push(list);
        }
        Ok(out)
    }

    /// Files on disk per post id of the group: (count, bytes).
    fn on_disk_by_post(
        &self,
        group: &[(SiteId, String)],
        service: &str,
    ) -> Result<HashMap<String, (usize, i64)>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT post_id, dest, size FROM library_files
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND missing_at IS NULL",
        )?;
        let mut out: HashMap<String, (usize, i64)> = HashMap::new();
        let mut seen = HashSet::new();
        for (s, id) in group {
            let rows = st.query_map(params![s.as_str(), service, id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            })?;
            for (post, dest, size) in rows.flatten() {
                if seen.insert(dest.clone()) {
                    let e = out.entry(post).or_default();
                    e.0 += 1;
                    e.1 += size.unwrap_or(0);
                }
            }
        }
        Ok(out)
    }

    fn posts_on_site(&self, group: &[(SiteId, String)], service: &str) -> Option<i64> {
        let conn = self.db.conn().ok()?;
        group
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
            .max()
    }

    /// Save (or with None, remove) the creator's rule on every linked site.
    /// Queued downloads of versions it now skips are removed.
    pub fn set_version_rule(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        rule: Option<&VersionRule>,
    ) -> Result<VersionResult> {
        let rule = rule.map(VersionRule::cleaned).transpose()?;
        let group = self.creator_group(site, service, creator_id)?;
        {
            let conn = self.db.conn()?;
            for (s, id) in &group {
                match &rule {
                    None => {
                        conn.execute(
                            "DELETE FROM version_rules WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                            params![s.as_str(), service, id],
                        )?;
                    }
                    Some(r) => {
                        conn.execute(
                            "INSERT INTO version_rules (site, service, creator_id, markers, window_hours, joined, updated_at, in_text)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                             ON CONFLICT(site, service, creator_id) DO UPDATE SET
                               markers = excluded.markers, window_hours = excluded.window_hours,
                               joined = excluded.joined, updated_at = excluded.updated_at,
                               in_text = excluded.in_text",
                            params![
                                s.as_str(),
                                service,
                                id,
                                serde_json::to_string(&r.markers)?,
                                r.window_hours,
                                (!r.joined.is_empty()).then(|| serde_json::to_string(&r.joined)).transpose()?,
                                now(),
                                r.in_text as i64
                            ],
                        )?;
                    }
                }
                conn.execute(
                    "UPDATE version_suggestions SET state = ?4
                     WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND state = 'new'",
                    params![s.as_str(), service, id, if rule.is_some() { APPLIED } else { DISMISSED }],
                )?;
            }
        }
        let mut out = VersionResult::default();
        if rule.is_some() {
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT id, post_id, total_bytes FROM downloads
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3
                   AND status IN ('queued', 'paused', 'failed')",
            )?;
            let mut queued: Vec<(SiteId, String, i64, String, Option<i64>)> = Vec::new();
            for (s, id) in &group {
                for row in st.query_map(params![s.as_str(), service, id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                    ))
                })? {
                    let (dl, post, size) = row?;
                    queued.push((*s, id.clone(), dl, post, size));
                }
            }
            drop(st);
            drop(conn);
            let mut verdict: HashMap<(SiteId, String), bool> = HashMap::new();
            let mut gone = Vec::new();
            let mut posts = HashSet::new();
            for (s, cid, dl, post_id, size) in queued {
                let skip = *verdict.entry((s, post_id.clone())).or_insert_with(|| {
                    self.cached_post(s, service, &cid, &post_id)
                        .ok()
                        .flatten()
                        .is_some_and(|p| self.better_version(&p).is_some())
                });
                if skip {
                    gone.push(dl);
                    posts.insert(post_id);
                    out.files += 1;
                    out.bytes += size.unwrap_or(0);
                }
            }
            out.posts = posts.len();
            let conn = self.db.conn()?;
            for id in gone {
                conn.execute("DELETE FROM downloads WHERE id = ?1", [id])?;
            }
        }
        self.recount_group_posts(&group, service)?;
        if rule.as_ref().is_some_and(|r| r.in_text) {
            crate::linkscan::wake();
        }
        let _ = self.app.emit("downloads-changed", ());
        let _ = self.app.emit("version-suggestions-changed", ());
        Ok(out)
    }

    /// Offer the best usable lower tier when an original download or
    /// external listing has failed. This doesn't leave the higher post or
    /// mistake loading just its preview for a complete original.
    pub fn version_playback_fallback(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Result<Option<PlaybackFallback>> {
        let Some(rule) = self.version_rule(site, service, creator_id)? else {
            return Ok(None);
        };
        let Some(post) = self.cached_post(site, service, creator_id, post_id)? else {
            return Ok(None);
        };
        let group = self.creator_group(site, service, creator_id)?;
        let failed = self.failed_posts(&group, service)?;
        let unavailable = self.external_share_unavailable(&post);
        if !unavailable
            && (!failed.contains(post_id)
                || self.library_says_complete(site, service, creator_id, post_id)?)
        {
            return Ok(None);
        }
        let window = rule.window_hours.max(1) * 3600;
        let range = (post.published - window, post.published + window);
        let m = self.matcher(&rule, &group, service, Some(range))?;
        let Some((rank, base)) = m.classify(&post.id, &post.title) else {
            return Ok(None);
        };
        let near = self.group_posts_between(&group, service, range.0, range.1)?;
        // A complete copy from another mirror is already a full original.
        if near.iter().any(|p| {
            p.id == post.id
                && p.site != site
                && self
                    .library_says_complete(p.site, &p.service, &p.creator_id, &p.id)
                    .unwrap_or(false)
        }) {
            return Ok(None);
        }
        let best = near
            .iter()
            .filter_map(|p| {
                let (r, b) = m.classify(&p.id, &p.title)?;
                (r > rank && p.id != post.id && same_base(&b, &base) && self.usable(p, &failed))
                    .then_some((r, p.site != site, p))
            })
            .min_by_key(|(r, mirror, _)| (*r, *mirror));
        Ok(best.map(|(_, _, p)| PlaybackFallback {
            site: p.site,
            service: p.service.clone(),
            creator_id: p.creator_id.clone(),
            post_id: p.id.clone(),
            title: crate::paths::post_title(p),
        }))
    }

    /// A file of `post_id` failed for good: queue the lower versions that
    /// were left out because of it.
    pub fn queue_version_backup(
        &self,
        site: &str,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Result<usize> {
        let Ok(site) = SiteId::parse(site) else {
            return Ok(0);
        };
        let Some(rule) = self.version_rule(site, service, creator_id)? else {
            return Ok(0);
        };
        let Some(failed) = self.cached_post(site, service, creator_id, post_id)? else {
            return Ok(0);
        };
        let group = self.creator_group(site, service, creator_id)?;
        let window = rule.window_hours.max(1) * 3600;
        let m = self.matcher(&rule, &group, service, Some((failed.published - window, failed.published + window)))?;
        let Some((rank, base)) = m.classify(&failed.id, &failed.title) else {
            return Ok(0);
        };
        let near = self.group_posts_between(
            &group,
            service,
            failed.published - m.window,
            failed.published + m.window,
        )?;
        let creator_name: String = self
            .db
            .conn()?
            .query_row(
                "SELECT creator_name FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3
                   AND post_id = ?4 LIMIT 1",
                params![site.as_str(), service, creator_id, post_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_else(|| creator_id.to_string());
        let mut n = 0;
        for q in near {
            let Some((r, b)) = m.classify(&q.id, &q.title) else {
                continue;
            };
            if r <= rank || !same_base(&b, &base) || self.better_version(&q).is_some() {
                continue;
            }
            if self.post_complete(&q)? {
                continue;
            }
            let added = self.enqueue_post(&q, &creator_name, 0)?;
            if added > 0 {
                log::info!(
                    "post {post_id}: a file failed for good; queued the lower version {} ({added} files)",
                    q.id
                );
            }
            n += added;
        }
        Ok(n)
    }

    /// Delete from disk the creator's lower versions whose better version
    /// is on disk too. Their folders go when nothing else is left in them.
    pub fn delete_lower_versions(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<VersionResult> {
        let Some(rule) = self.version_rule(site, service, creator_id)? else {
            return Ok(VersionResult::default());
        };
        let group = self.creator_group(site, service, creator_id)?;
        let m = self.matcher(&rule, &group, service, None)?;
        let posts = self.group_posts(&group, service)?;
        let mut seen = HashSet::new();
        let uniq: Vec<Post> = posts.into_iter().filter(|p| seen.insert(p.id.clone())).collect();
        let items: Vec<Item> = uniq
            .iter()
            .map(|p| Item {
                id: p.id.clone(),
                title: p.title.clone(),
                published: p.published,
            })
            .collect();
        let failed = self.failed_posts(&group, service)?;
        let disk = self.on_disk_by_post(&group, service)?;
        let lower = lower_versions(&m, &items);
        let doomed: HashSet<String> = lower
            .iter()
            .filter(|(_, better)| {
                better.iter().any(|&j| {
                    self.usable(&uniq[j], &failed) && disk.get(&uniq[j].id).is_some_and(|d| d.0 > 0)
                })
            })
            .map(|(&i, _)| items[i].id.clone())
            .collect();
        let conn = self.db.conn()?;
        let mut out = VersionResult::default();
        let mut dirs = HashSet::new();
        let mut gone = Vec::new();
        {
            let mut st = conn.prepare(
                "SELECT id, post_id, dest, size FROM library_files WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
            )?;
            for (s, id) in &group {
                for row in st.query_map(params![s.as_str(), service, id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                    ))
                })? {
                    let row = row?;
                    if doomed.contains(&row.1) {
                        gone.push(row);
                    }
                }
            }
        }
        let mut posts = HashSet::new();
        for (lib, post, dest, size) in gone {
            match std::fs::remove_file(&dest) {
                Ok(()) => {
                    out.files += 1;
                    out.bytes += size.unwrap_or(0);
                    posts.insert(post);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    log::warn!("could not delete {dest}: {e}");
                    continue;
                }
            }
            if let Some(d) = std::path::Path::new(&dest).parent() {
                dirs.insert(d.to_path_buf());
            }
            conn.execute("DELETE FROM library_files WHERE id = ?1", [lib])?;
            conn.execute("DELETE FROM downloads WHERE dest = ?1", [&dest])?;
        }
        out.posts = posts.len();
        drop(conn);
        // A post folder left with only its post.json and link files goes too.
        let root = std::path::PathBuf::from(&self.settings().download_root);
        for d in dirs {
            if d == root {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&d) else {
                continue;
            };
            let names: Vec<std::path::PathBuf> = entries.flatten().map(|e| e.path()).collect();
            let own = |p: &std::path::PathBuf| {
                p.is_file()
                    && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                        n == "post.json"
                            || doomed.iter().any(|id| {
                                n == format!("{id}.json")
                                    || n == format!("{id}.url")
                                    || n == format!("{id}.webloc")
                                    || n == format!("{id}.desktop")
                            })
                    })
            };
            if names.iter().all(own) {
                for p in &names {
                    let _ = std::fs::remove_file(p);
                }
                let _ = std::fs::remove_dir(&d);
            }
        }
        log::info!(
            "deleted {} files ({} bytes) of {} lower versions",
            out.files,
            out.bytes,
            out.posts
        );
        self.recount_group_posts(&group, service)?;
        let _ = self.app.emit("downloads-changed", ());
        Ok(out)
    }

    // ---- suggestions ---------------------------------------------------------------

    /// The creator group's stored posts, light (no post data).
    fn light_items(&self, group: &[(SiteId, String)], service: &str) -> Result<Vec<Item>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT id, COALESCE(title, ''), published FROM posts
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
        )?;
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for (s, id) in group {
            for row in st.query_map(params![s.as_str(), service, id], |r| {
                Ok(Item {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    published: r.get(2)?,
                })
            })? {
                let it = row?;
                if seen.insert(it.id.clone()) {
                    out.push(it);
                }
            }
        }
        Ok(out)
    }

    /// Rules that would find versions among the creator's stored posts,
    /// most posts skipped first: rules saved for other creators, ones found
    /// in these titles, and a few common ones.
    pub fn version_candidates(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<Vec<Suggestion>> {
        let group = self.creator_group(site, service, creator_id)?;
        let items = self.light_items(&group, service)?;
        self.candidates_for(site, service, creator_id, &items)
    }

    fn candidates_for(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        items: &[Item],
    ) -> Result<Vec<Suggestion>> {
        let known = self.known_rules()?;
        let mut tried: Vec<(VersionRule, &str)> = Vec::new();
        let mut keys = HashSet::new();
        for r in &known {
            if keys.insert(r.key()) {
                tried.push((r.clone(), "reused"));
            }
        }
        if let Some(r) = detect(items, &known) {
            if keys.insert(r.key()) {
                tried.push((r, "detected"));
            }
        }
        for r in presets() {
            if keys.insert(r.key()) {
                tried.push((r, "preset"));
            }
        }
        let (name, avatar_url) = {
            let conn = self.db.conn()?;
            self.local_creator_on(&conn, site, service, creator_id)?
                .map(|c| (c.display_name.clone().unwrap_or(c.name.clone()), c.avatar_url.clone()))
                .unwrap_or_else(|| (creator_id.to_string(), None))
        };
        let mut out = Vec::new();
        for (rule, source) in tried {
            let m = Matcher::new(&rule);
            let skips = lower_versions(&m, items).len();
            let min = if source == "reused" { 1 } else { 2 };
            if skips < min {
                continue;
            }
            let groups = version_groups(&m, items);
            out.push(Suggestion {
                site,
                service: service.to_string(),
                creator_id: creator_id.to_string(),
                name: name.clone(),
                avatar_url: avatar_url.clone(),
                rule,
                source: source.to_string(),
                groups: groups.len(),
                skips,
                examples: groups
                    .iter()
                    .take(3)
                    .map(|g| Example {
                        titles: {
                            let mut seen = HashSet::new();
                            g.iter()
                                .filter(|&&(i, _)| seen.insert(items[i].title.clone()))
                                .map(|&(i, r)| (items[i].title.clone(), r))
                                .collect()
                        },
                    })
                    .collect(),
                checked_at: now(),
            });
        }
        let pref = |s: &str| match s {
            "reused" => 0,
            "detected" => 1,
            _ => 2,
        };
        out.sort_by(|a, b| b.skips.cmp(&a.skips).then(pref(&a.source).cmp(&pref(&b.source))));
        Ok(out)
    }

    /// The suggested rule for a creator without one, worked out again only
    /// when its stored posts changed. None once dismissed or applied.
    pub fn version_suggestion(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<Option<Suggestion>> {
        if self.version_rule(site, service, creator_id)?.is_some() {
            return Ok(None);
        }
        let group = self.creator_group(site, service, creator_id)?;
        let items = self.light_items(&group, service)?;
        // Saved for the group's first site (the one that has the rows).
        let conn = self.db.conn()?;
        let mut cached: Option<(String, i64, Option<String>, String)> = None;
        for (s, id) in &group {
            cached = conn
                .query_row(
                    "SELECT state, posts_seen, data, markers FROM version_suggestions
                     WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                    params![s.as_str(), service, id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            if cached.is_some() {
                break;
            }
        }
        drop(conn);
        if let Some((state, seen, data, _)) = &cached {
            if *seen == items.len() as i64 {
                return Ok(match state.as_str() {
                    NEW => data.as_deref().and_then(|d| serde_json::from_str(d).ok()),
                    _ => None,
                });
            }
        }
        let best = self
            .candidates_for(site, service, creator_id, &items)?
            .into_iter()
            .next();
        let markers = best.as_ref().map(|b| b.rule.key()).unwrap_or_default();
        // Dismissed stays dismissed while the suggestion is the same.
        let state = match (&cached, &best) {
            (Some((st, _, _, m)), Some(_)) if (st == DISMISSED || st == APPLIED) && *m == markers => {
                st.clone()
            }
            (_, Some(_)) => NEW.to_string(),
            (_, None) => NONE.to_string(),
        };
        let conn = self.db.conn()?;
        for (s, id) in &group {
            conn.execute(
                "DELETE FROM version_suggestions WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                params![s.as_str(), service, id],
            )?;
        }
        conn.execute(
            "INSERT INTO version_suggestions (site, service, creator_id, state, markers, posts_seen, data, checked_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                site.as_str(),
                service,
                creator_id,
                state,
                markers,
                items.len() as i64,
                best.as_ref().map(serde_json::to_string).transpose()?,
                now()
            ],
        )?;
        Ok(if state == NEW { best } else { None })
    }

    /// Don't suggest this again (until a different rule would be).
    pub fn dismiss_version_suggestion(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<()> {
        let group = self.creator_group(site, service, creator_id)?;
        let conn = self.db.conn()?;
        for (s, id) in group {
            conn.execute(
                "UPDATE version_suggestions SET state = ?4 WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                params![s.as_str(), service, id, DISMISSED],
            )?;
        }
        let _ = self.app.emit("version-suggestions-changed", ());
        Ok(())
    }

    /// Open suggestions for My creators (followed, or with files
    /// downloaded), most posts skipped first.
    pub fn version_suggestions(&self) -> Result<Vec<Suggestion>> {
        let mine: HashSet<(SiteId, String, String)> = self.my_creator_keys()?.into_iter().collect();
        let rows: Vec<String> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT data FROM version_suggestions WHERE state = 'new' AND data IS NOT NULL",
            )?;
            let rows = st.query_map([], |r| r.get::<_, String>(0))?.flatten().collect();
            rows
        };
        let mut out: Vec<Suggestion> = rows
            .into_iter()
            .filter_map(|d| serde_json::from_str::<Suggestion>(&d).ok())
            .filter(|s| {
                self.creator_group(s.site, &s.service, &s.creator_id)
                    .unwrap_or_default()
                    .into_iter()
                    .any(|(site, id)| mine.contains(&(site, s.service.clone(), id)))
            })
            .collect();
        out.sort_by(|a, b| b.skips.cmp(&a.skips).then(a.name.cmp(&b.name)));
        Ok(out)
    }

    /// Followed creators and everyone with files downloaded.
    pub(crate) fn my_creator_keys(&self) -> Result<Vec<(SiteId, String, String)>> {
        let mut keys: Vec<(SiteId, String, String)> = self
            .subscriptions()?
            .into_iter()
            .map(|s| (s.site, s.service, s.creator_id))
            .collect();
        {
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT site, service, creator_id FROM library_files GROUP BY 1, 2, 3",
            )?;
            for row in st.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })? {
                let (s, service, id) = row?;
                if let Ok(s) = SiteId::parse(&s) {
                    keys.push((s, service, id));
                }
            }
        }
        Ok(keys)
    }

    /// Look for versions among My creators (each creator once, over its
    /// linked sites).
    pub fn check_version_suggestions(&self) -> Result<CheckResult> {
        let keys = self.my_creator_keys()?;
        let mut done: HashSet<(SiteId, String, String)> = HashSet::new();
        let mut out = CheckResult::default();
        for (site, service, id) in keys {
            if done.contains(&(site, service.clone(), id.clone())) {
                continue;
            }
            for (s, i) in self.creator_group(site, &service, &id)? {
                done.insert((s, service.clone(), i));
            }
            out.checked += 1;
            match self.version_suggestion(site, &service, &id) {
                Ok(Some(_)) => out.found += 1,
                Ok(None) => {}
                Err(e) => log::warn!("versions of {service}/{id}: {e}"),
            }
        }
        // Same pass: creators to suggest "Hide preview GIFs" for.
        match self.check_gif_suggestions() {
            Ok(n) => out.found += n,
            Err(e) => log::warn!("preview GIF suggestions: {e}"),
        }
        let _ = self.app.emit("version-suggestions-changed", ());
        Ok(out)
    }

    /// `check_version_suggestions` now and then, off the async threads.
    /// Suggestions worked out by an earlier way of finding markers are
    /// worked out again (dismissed ones stay dismissed).
    pub fn check_version_suggestions_later(self: &Arc<Self>) {
        const KEY: &str = "versions.detect";
        if self.db.get_setting(KEY).ok().flatten().as_deref() != Some(DETECT_VERSION) {
            if let Ok(conn) = self.db.conn() {
                let _ = conn.execute(
                    "DELETE FROM version_suggestions WHERE state IN ('new', 'none')",
                    [],
                );
            }
            let _ = self.db.set_setting(KEY, DETECT_VERSION);
        }
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(120)).await;
            loop {
                let c = me.clone();
                let r = tauri::async_runtime::spawn_blocking(move || c.check_version_suggestions())
                    .await;
                if let Ok(Ok(r)) = r {
                    log::info!(
                        "versions: checked {} creators, {} with a suggestion",
                        r.checked,
                        r.found
                    );
                }
                tokio::time::sleep(std::time::Duration::from_secs(6 * 3600)).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(m: &[&str]) -> VersionRule {
        VersionRule {
            markers: m.iter().map(|s| s.to_string()).collect(),
            window_hours: DEFAULT_WINDOW_HOURS,
            joined: Vec::new(),
            in_text: false,
        }
    }

    fn item(id: &str, title: &str, h: i64) -> Item {
        Item {
            id: id.into(),
            title: title.into(),
            published: 1_700_000_000 + h * 3600,
        }
    }

    #[test]
    fn tiers_from_descriptions() {
        // Dazzworks3d: the tier is the first line of the description.
        let mut r = rule(&["Tier 3", "Tier 2", "Tier 1"]);
        r.in_text = true;
        let texts: HashMap<String, String> = [
            ("a", "FN Remedy & Toxin for G8F Tier 3 Release Double the danger"),
            ("b", "FN Remedy for G8F Tier 2 Release Remedy makes her debut"),
            ("c", "FN Remedy Morphs for G8F Tier 1 Release Genesis 8 Female"),
            ("d", "Steve G8M Public Free Release While this would normally be a Tier 1 release"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let m = Matcher::with_texts(&r, texts);
        assert_eq!(m.classify("b", "💉 FN Remedy for G8F 💉"), Some((1, "fn remedy for g8f".into())));
        // A title marker still counts; no text known yet: left alone.
        assert_eq!(m.classify("x", "Scene Tier 1").unwrap().0, 2);
        assert_eq!(m.classify("y", "Scene"), None);
        // The first marker in the text.
        assert_eq!(m.classify("d", "Steve").unwrap().0, 2);
        let items = vec![
            item("a", "💊 FN Remedy & Toxin for G8F 💀", 0),
            item("b", "💉 FN Remedy for G8F 💉", 24),
            item("c", "💉 FN Remedy Morphs for G8F 💉", 72),
        ];
        let lower = lower_versions(&m, &items);
        assert_eq!(lower.get(&1), Some(&vec![0]));
        assert_eq!(lower.get(&2), Some(&vec![1]));
        // Off: titles only, nothing matched.
        assert!(lower_versions(&Matcher::new(&rule(&["Tier 3", "Tier 2", "Tier 1"])), &items).is_empty());
    }

    #[test]
    fn classifies_titles_by_marker() {
        let m = Matcher::new(&rule(&["without watermark", "2k", "720p", "IMAGE"]));
        assert_eq!(
            m.classify("", "Tifa Lockhart (without watermark)"),
            Some((0, "tifa lockhart".into()))
        );
        assert_eq!(m.classify("", "Tifa Lockhart [2K]"), Some((1, "tifa lockhart".into())));
        assert_eq!(m.classify("", "Tifa Lockhart - 720p"), Some((2, "tifa lockhart".into())));
        assert_eq!(m.classify("", "Tifa Lockhart IMAGE"), Some((3, "tifa lockhart".into())));
        // No marker, and no "unmarked" entry: not covered.
        assert_eq!(m.classify("", "Tifa Lockhart"), None);
        // A title that is only the marker has nothing to compare.
        assert_eq!(m.classify("", "(2K)"), None);
        // The longest marker wins.
        let m = Matcher::new(&rule(&["without watermark", "watermark"]));
        assert_eq!(m.classify("", "Scene (Without Watermark)").unwrap().0, 0);
        assert_eq!(m.classify("", "Scene (watermark)").unwrap().0, 1);
        // The plain title as a version.
        let m = Matcher::new(&rule(&["MAX", ""]));
        assert_eq!(m.classify("", "Comic 12 MAX"), Some((0, "comic 12".into())));
        assert_eq!(m.classify("", "Comic 12"), Some((1, "comic 12".into())));
    }

    #[test]
    fn lower_versions_need_a_better_one_nearby() {
        let m = Matcher::new(&rule(&["HD", "SD"]));
        let items = vec![
            item("1", "Beach day (HD)", 0),
            item("2", "Beach day (SD)", 1),
            item("3", "Gym (SD)", 0),
            // Same title, but weeks later: another post.
            item("4", "Beach day (SD)", 24 * 30),
        ];
        let lower = lower_versions(&m, &items);
        assert_eq!(lower.len(), 1);
        assert_eq!(lower[&1], vec![0]);
        let groups = version_groups(&m, &items);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0], vec![(0, 0), (1, 1)]);
    }

    #[test]
    fn tiers_and_titles_with_extra_words() {
        assert!(same_base("tifa", "tifa"));
        assert!(same_base("agapi scene", "agapi scene version out now"));
        assert!(!same_base("tifa", "tifa lockhart"));
        assert!(!same_base("beach day", "gym day"));

        let mut r = rule(&["4K 120FPS", "4K 60FPS", "1080p", "WIP Preview"]);
        r.window_hours = 168;
        let m = Matcher::new(&r);
        let items = vec![
            item("1", "Tifa Shower - WIP Preview", 0),
            item("2", "Tifa Shower 4K 120FPS version out now", 80),
            item("3", "Tifa Shower 4K 60FPS", 80),
            item("4", "Tifa Shower 1080P 60FPS", 81),
        ];
        let lower = lower_versions(&m, &items);
        let mut skipped: Vec<usize> = lower.keys().copied().collect();
        skipped.sort();
        assert_eq!(skipped, vec![0, 2, 3]);
        let groups = version_groups(&m, &items);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 4);

        // 4K 120 and 4K 60 as one tier: both kept.
        r.joined = vec![false, true, false, false];
        let r = r.cleaned().unwrap();
        assert_eq!(r.key(), "4k 120fps = 4k 60fps > 1080p > wip preview");
        let m = Matcher::new(&r);
        let lower = lower_versions(&m, &items);
        let mut skipped: Vec<usize> = lower.keys().copied().collect();
        skipped.sort();
        assert_eq!(skipped, vec![0, 3]);
    }

    #[test]
    fn names_before_the_same_words_are_not_markers() {
        // Dazzworks3d: a few releases a week, each "<name> for G8F" and
        // "<name> Morphs for G8F": the names aren't versions.
        let names = [
            "CoD Laura Croft", "DBH Rose Chapman", "FN Remedy", "MR Undead Queen", "SF6 AKI", "FN Hela",
            "SF6 Viper", "TK8 Steve Fox", "FN Rumi", "MR Mantis",
        ];
        let mut items = Vec::new();
        for (i, n) in names.iter().enumerate() {
            let h = i as i64 * 30;
            items.push(item(&format!("{i}a"), &format!("{n} for G8F"), h));
            items.push(item(&format!("{i}b"), &format!("{n} Morphs for G8F"), h + 10));
        }
        // "Morphs" is a version word here (the plain title is the full
        // release); the names never are.
        let got = detect(&items, &[]).map(|r| r.markers);
        assert_eq!(got, Some(vec!["".to_string(), "Morphs".to_string()]));
        // Real versions among them are still found.
        for (i, n) in ["Beach Day", "Gym Night"].iter().enumerate() {
            let h = 1000 + i as i64 * 200;
            items.push(item(&format!("v{i}h"), &format!("{n} (HD)"), h));
            items.push(item(&format!("v{i}s"), &format!("{n} (SD)"), h + 1));
        }
        let got = detect(&items, &[]).map(|r| r.markers).unwrap();
        assert!(!got.iter().any(|m| names.iter().any(|n| n.eq_ignore_ascii_case(m))), "{got:?}");
    }

    #[test]
    fn finds_markers_and_orders_them() {
        let items = vec![
            item("1", "Tifa (without watermark)", 0),
            item("2", "Tifa (2K)", 0),
            item("3", "Tifa (720p)", 0),
            item("4", "Tifa (IMAGE)", 0),
            item("5", "Aerith (without watermark)", 100),
            item("6", "Aerith (2K)", 100),
            item("7", "Aerith (720p)", 100),
            item("8", "Aerith (IMAGE)", 101),
            // Parts aren't versions.
            item("9", "Comic part 1", 200),
            item("10", "Comic part 2", 200),
            item("11", "Story vol 3", 300),
            item("12", "Story vol 4", 300),
        ];
        let r = detect(&items, &[]).unwrap();
        assert_eq!(r.markers, vec!["without watermark", "2K", "720p", "IMAGE"]);

        let items = vec![
            item("1", "Lily MAX", 0),
            item("2", "Lily", 1),
            item("3", "Rose MAX", 100),
            item("4", "Rose", 100),
        ];
        let r = detect(&items, &[]).unwrap();
        assert_eq!(r.markers, vec!["MAX", ""]);

        // An existing rule's order wins over how the markers sound.
        let items = vec![
            item("1", "Lily (SD)", 0),
            item("2", "Lily (HD)", 0),
            item("3", "Rose (SD)", 100),
            item("4", "Rose (HD)", 100),
        ];
        assert_eq!(detect(&items, &[]).unwrap().markers, vec!["HD", "SD"]);
        let theirs = rule(&["sd", "hd"]);
        assert_eq!(detect(&items, &[theirs]).unwrap().markers, vec!["SD", "HD"]);

        // Names that differ along with the marker aren't markers.
        let items = vec![
            item("1", "Lily HD", 0),
            item("2", "Lily SD", 0),
            item("3", "Rose HD", 1),
            item("4", "Rose SD", 1),
        ];
        assert_eq!(detect(&items, &[]).unwrap().markers, vec!["HD", "SD"]);

        // A series with one title and different names isn't versions.
        let items = vec![
            item("1", "Request : Adaa", 0),
            item("2", "Request : Asheee", 1),
            item("3", "Request : Fragileee", 2),
            item("4", "Request : Adaa", 3),
            item("5", "Request : Harley Quinnn", 4),
        ];
        assert!(detect(&items, &[]).is_none());

        // A single pair isn't enough.
        let items = vec![item("1", "Lily (SD)", 0), item("2", "Lily (HD)", 0)];
        assert!(detect(&items, &[]).is_none());
    }

    #[test]
    fn lower_versions_are_skipped_until_the_better_one_fails() {
        use crate::db::Db;
        use crate::http::Http;
        use crate::settings::Settings;
        use crate::sites::{MediaFile, MediaKind};
        let tmp = std::env::temp_dir().join(format!("stashddl-versions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into_owned(),
            ..Default::default()
        };
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db.clone(),
            http,
            settings,
            crate::storage::Dirs::for_test(&tmp),
        ));
        let post = |creator: &str, id: &str, title: &str, h: i64| Post {
            site: SiteId::Cumst,
            service: "patreon".into(),
            creator_id: creator.into(),
            creator_name: None,
            id: id.into(),
            title: title.into(),
            text: String::new(),
            html: None,
            published: 1_700_000_000 + h * 3600,
            added: 0,
            edited: None,
            files: vec![MediaFile {
                kind: MediaKind::Video,
                url: format!("https://example.com/{id}.mp4"),
                alternates: vec![],
                name: format!("{id}.mp4"),
                thumb_url: None,
                thumbhash: None,
                sha256: None,
                md5: None,
                uploaded: None,
                size: Some(1000),
                width: None,
                height: None,
                duration_ms: None,
            }],
            tags: vec![],
            is_detail: false,
            prev_id: None,
            next_id: None,
            cover_url: None,
            unlisted_files: 0,
            links: vec![],
            passwords: Vec::new(),
            skipped: Vec::new(),
            versions: Vec::new(),
            auto_tags: None,
            embed: None,
            revisions: Vec::new(),
            preview: None,
        };
        let posts = [
            post("197366", "1", "Beach day (HD)", 0),
            post("197366", "2", "Beach day (SD)", 1),
            post("197366", "3", "Gym (HD)", 100),
            post("197366", "4", "Gym (SD)", 100),
            post("197366", "5", "Sketch", 200),
        ];
        for p in &posts {
            core.store_post_data(p).unwrap();
        }
        let urls = || -> Vec<String> {
            db.conn()
                .unwrap()
                .prepare("SELECT url FROM downloads ORDER BY id")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(|u| u.unwrap())
                .collect()
        };

        // Suggested from the titles; nothing is skipped until it's saved.
        let s = core
            .version_suggestion(SiteId::Cumst, "patreon", "197366")
            .unwrap()
            .unwrap();
        assert_eq!(s.rule.markers, vec!["HD", "SD"]);
        assert_eq!((s.skips, s.groups), (2, 2));
        assert!(core.skip_list(&posts[1]).is_empty());
        // Listed once it's one of My creators (here: something downloaded).
        assert!(core.version_suggestions().unwrap().is_empty());
        db.conn()
            .unwrap()
            .execute(
                "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, completed_at)
                 VALUES ('cumst', 'patreon', '197366', '0', 'u', '/nowhere', 'x', 0)",
                [],
            )
            .unwrap();
        assert_eq!(core.version_suggestions().unwrap().len(), 1);

        core.set_version_rule(SiteId::Cumst, "patreon", "197366", Some(&s.rule))
            .unwrap();
        assert!(core.version_suggestions().unwrap().is_empty());
        let skipped = core.skip_list(&posts[1]);
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].reason.starts_with(LOWER_VERSION));
        for p in &posts[..2] {
            core.enqueue_post(p, "Creator", 0).unwrap();
        }
        assert_eq!(urls(), vec!["https://example.com/1.mp4"]);

        let lower = core
            .lower_versions_among(
                SiteId::Cumst,
                "patreon",
                "197366",
                &["1".into(), "2".into(), "4".into(), "5".into()],
            )
            .unwrap();
        let ids: Vec<(&str, &str)> = lower
            .iter()
            .map(|l| (l.post_id.as_str(), l.better_id.as_str()))
            .collect();
        assert_eq!(ids, vec![("2", "1"), ("4", "3")]);
        let preview = core
            .version_preview(SiteId::Cumst, "patreon", "197366", &s.rule)
            .unwrap();
        assert_eq!((preview.group_count, preview.skip_posts), (2, 2));
        assert!(preview.groups.iter().all(|g| g[0].kept && !g[1].kept));

        // The HD file fails for good: the SD version is downloaded instead.
        db.conn()
            .unwrap()
            .execute("UPDATE downloads SET status = 'failed' WHERE post_id = '1'", [])
            .unwrap();
        let n = core
            .queue_version_backup("cumst", "patreon", "197366", "1")
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(
            urls(),
            vec!["https://example.com/1.mp4", "https://example.com/2.mp4"]
        );

        // A list without files doesn't mean the better version is empty;
        // its own page saying so does.
        let mut hd = post("197366", "6", "Pool (HD)", 300);
        hd.files.clear();
        let sd = post("197366", "7", "Pool (SD)", 300);
        core.store_post_data(&hd).unwrap();
        core.store_post_data(&sd).unwrap();
        assert_eq!(core.enqueue_post(&sd, "Creator", 0).unwrap(), 0);
        hd.is_detail = true;
        assert_eq!(core.enqueue_post(&hd, "Creator", 0).unwrap(), 1);
        assert!(urls().contains(&"https://example.com/7.mp4".to_string()));

        // Another creator with the same habit gets the saved rule offered.
        for p in [
            post("555", "a", "Lily [SD]", 0),
            post("555", "b", "Lily [HD]", 0),
        ] {
            core.store_post_data(&p).unwrap();
        }
        let s = core
            .version_suggestion(SiteId::Cumst, "patreon", "555")
            .unwrap()
            .unwrap();
        assert_eq!((s.source.as_str(), s.skips), ("reused", 1));
        core.dismiss_version_suggestion(SiteId::Cumst, "patreon", "555")
            .unwrap();
        assert!(core
            .version_suggestion(SiteId::Cumst, "patreon", "555")
            .unwrap()
            .is_none());
        let checked = core.check_version_suggestions().unwrap();
        assert_eq!(checked.found, 0);

        // A post has a preview but its external original can't be listed.
        // No failed download row exists for the original yet.
        let mut high = post("197366", "h", "Stars at night (HD)", 1000);
        high.is_detail = true;
        let dead = "https://mega.nz/file/ABCDEFGH#preview-test-key";
        high.text = dead.into();
        high.files[0].url = "https://example.com/stars-preview.gif".into();
        high.files[0].name = "stars-preview.gif".into();
        high.files[0].kind = MediaKind::Image;
        let low = post("197366", "l", "Stars at night (SD)", 1000);
        core.store_post_data(&high).unwrap();
        core.store_post_data(&low).unwrap();
        // Before the app has tried it, consider the original pending, not dead.
        assert!(core.better_version(&low).is_some());
        db.conn().unwrap().execute(
            "INSERT INTO external_links (link, error, fetched_at) VALUES (?1, 'file removed', 1)",
            [dead],
        ).unwrap();
        assert!(core.better_version(&low).is_none());
        assert_eq!(
            core.version_playback_fallback(SiteId::Cumst, "patreon", "197366", "h")
                .unwrap()
                .unwrap()
                .post_id,
            "l"
        );
        assert_eq!(core.enqueue_post(&high, "Creator", 0).unwrap(), 2);
        assert!(urls().contains(&low.files[0].url));

        // The local GIF is not enough to mark the original complete. A
        // known alternate of a working attachment is not another missing file.
        let saved = |p: &Post, label: &str| {
            let dest = tmp.join(label);
            std::fs::write(&dest, b"local fixture").unwrap();
            db.conn().unwrap().execute(
                "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, completed_at)
                 VALUES ('cumst', 'patreon', '197366', ?1, ?2, ?3, ?4, 0)",
                params![p.id, p.files[0].url, dest.to_string_lossy(), p.files[0].name],
            ).unwrap();
            dest
        };
        saved(&high, "saved-preview.gif");
        let low_dest = saved(&low, "saved-lower.mp4");
        assert!(!core.post_complete(&high).unwrap());
        let st = &core
            .post_download_states(SiteId::Cumst, "patreon", "197366", &["h".into()])
            .unwrap()[0];
        assert_eq!((st.state, st.done, st.total), ("partial", 1, 2));
        assert_eq!(core.enqueue_post(&high, "Creator", 0).unwrap(), 0);
        let mut known_mirror = high.clone();
        known_mirror.files[0]
            .alternates
            .push(crate::sites::Alternate {
                url: dead.into(),
                label: "Mirror".into(),
                size: None,
            });
        assert!(core.post_complete(&known_mirror).unwrap());

        // A rescrape replaces a failed original URL with one that still
        // maps to the same output name. Retry the new source, never append
        // the old source's partial bytes or replace the usable lower copy.
        let mut original = high.files[0].clone();
        original.url = dead.into();
        original.name = "original.mp4".into();
        original.kind = MediaKind::Video;
        high.files.push(original);
        core.enqueue_post(&high, "Creator", 0).unwrap();
        let dest: String = db.conn().unwrap().query_row(
            "UPDATE downloads SET status = 'failed' WHERE post_id = 'h' AND url = ?1 RETURNING dest",
            [dead], |r| r.get(0),
        ).unwrap();
        let part = crate::download::part_path(std::path::Path::new(&dest));
        std::fs::create_dir_all(part.parent().unwrap()).unwrap();
        std::fs::write(&part, b"old partial").unwrap();
        let recovered = "https://mega.nz/file/IJKLMNOP#new-share-test-key";
        high.text = recovered.into();
        high.files[1].url = recovered.into();
        assert_eq!(core.enqueue_post(&high, "Creator", 0).unwrap(), 1);
        assert!(urls().contains(&recovered.to_string()));
        assert!(!part.exists());
        db.conn()
            .unwrap()
            .execute(
                "UPDATE library_posts SET file_count = 1 WHERE post_id = 'h'",
                [],
            )
            .unwrap();
        assert!(!core
            .library_says_complete(SiteId::Cumst, "patreon", "197366", "h")
            .unwrap());
        assert_eq!(std::fs::read(low_dest).unwrap(), b"local fixture");
        drop(core);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn rules_are_cleaned() {
        assert!(rule(&["HD"]).cleaned().is_err());
        assert!(rule(&["HD", "(", "SD"]).cleaned().is_err());
        let r = rule(&[" HD ", "hd", "SD", ""]).cleaned().unwrap();
        assert_eq!(r.markers, vec!["HD", "SD", ""]);
    }
}
