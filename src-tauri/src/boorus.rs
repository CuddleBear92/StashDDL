//! Boorus (issue 22): find downloaded files on image boards by their MD5,
//! keep the booru posts' links and tags, show them, and send them to Hydrus.
//!
//! The boorus themselves (hosts, pacing, accounts, post URLs, tag kinds,
//! ratings) are data: `data/boorus.json`, which also notes the gallery-dl
//! version this was checked against. This file has the code per API family:
//! * Danbooru (danbooru.donmai.us, safebooru.donmai.us): `/posts.json`
//! * Gelbooru 0.2 (gelbooru.com, rule34.xxx, safebooru.org, tbib.org, xbooru.com): `index.php?page=dapi`
//! * e621 (e621.net, e926.net): `/posts.json`, a descriptive User-Agent
//! * Moebooru (yande.re, konachan.com, sakugabooru.com): `/post.json`
//! * Shimmie2 (rule34hentai.net): no API; its post lists and post pages
//!
//! Every lookup is paced per booru, and a file Hydrus already has is first
//! looked for among the URLs Hydrus knows for it: a booru post found there
//! isn't asked for again.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use std::sync::LazyLock as Lazy;
use parking_lot::Mutex;
use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::Core;
use crate::db::now;
use crate::error::{Error, Result};

/// The API a booru speaks; the code for each is below.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Danbooru,
    Gelbooru,
    E621,
    Moebooru,
    Shimmie,
    /// rule34.us: HTML pages, no API.
    Rule34us,
    /// rule34.xyz: its own JSON API; no hashes, re-encoded files.
    Rule34xyz,
    /// Sankaku Channel and Idol Complex: one JSON API; post ids are
    /// letters and digits, file links expire.
    Sankaku,
    /// Gelbooru Beta 0.1 (the booru.org boards): HTML pages, no API, no
    /// MD5s (files are named by SHA-1), tags without kinds.
    Gelbooru01,
}

/// A booru kind → Hydrus namespace map: "" no namespace, null drops the tag.
type NsMap = HashMap<String, Option<String>>;

/// What `boorus.json` says about an API family.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FamilyDef {
    /// `https://{host}/posts/{id}`
    post_url: String,
    /// The booru's search page: `https://{host}/posts?tags={tags}`
    search_url: String,
    /// Matched against a URL's path (and `?query`); group 1 is the post id.
    post_path: String,
    /// Danbooru: the post's tag fields.
    #[serde(default)]
    tag_fields: NsMap,
    /// Gelbooru's tag API types.
    #[serde(default)]
    tag_types: NsMap,
    /// `tag-type-…` classes on post pages.
    #[serde(default)]
    page_tag_types: NsMap,
    /// e621's grouped tags.
    #[serde(default)]
    tag_groups: NsMap,
    /// e621's tag API categories.
    #[serde(default)]
    tag_categories: NsMap,
    /// rule34.xyz's numbered tag types.
    #[serde(default)]
    type_numbers: NsMap,
    #[serde(default)]
    ratings: HashMap<String, String>,
}

/// One booru, from `boorus.json`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BooruDef {
    pub key: String,
    pub label: String,
    pub family: Family,
    pub host: String,
    #[serde(default)]
    pub other_hosts: Vec<String>,
    /// Where its pictures are, besides its hosts (and their subdomains).
    #[serde(default)]
    pub media_hosts: Vec<String>,
    /// Where its API is, when not on `host`.
    #[serde(default)]
    pub api: Option<String>,
    pub pace_ms: u64,
    /// The API doesn't answer without an account.
    #[serde(default)]
    pub needs_account: bool,
    /// No account fields (the API takes none).
    #[serde(default)]
    pub no_account: bool,
    /// Its thumbnails are tiny: cards can show its sample images instead
    /// (a setting per booru).
    #[serde(default)]
    pub small_thumbs: bool,
    #[serde(default)]
    pub user_label: Option<String>,
    #[serde(default)]
    pub key_help: Option<String>,
    /// Behind a browser check (bot protection) the user passes in a window.
    #[serde(default)]
    pub browser_check: bool,
    /// "booru.org" for its boards (added in Settings, not in boorus.json).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

#[derive(Deserialize)]
struct CatalogFile {
    families: HashMap<Family, FamilyDef>,
    boorus: Vec<BooruDef>,
}

struct Catalog {
    families: HashMap<Family, (FamilyDef, regex::Regex)>,
    boorus: Vec<Booru>,
}

static CATALOG: Lazy<Catalog> = Lazy::new(|| {
    let f: CatalogFile = serde_json::from_str(include_str!("../data/boorus.json")).expect("data/boorus.json");
    let families = f
        .families
        .into_iter()
        .map(|(k, d)| {
            let re = regex::Regex::new(&d.post_path).expect("boorus.json: postPath");
            (k, (d, re))
        })
        .collect();
    let boorus = f.boorus.into_iter().map(|d| Booru(Box::leak(Box::new(d)))).collect();
    Catalog { families, boorus }
});

/// Every booru: the catalog's, then the booru.org boards added in
/// Settings (`register_boards`). Replaced as a whole when boards are added
/// (a few hundred bytes each, never removed while running).
static REGISTRY: Lazy<parking_lot::RwLock<&'static [Booru]>> =
    Lazy::new(|| parking_lot::RwLock::new(Box::leak(CATALOG.boorus.clone().into_boxed_slice())));

/// booru.org's directory of boards (data/booru_org.json, from its Top list):
/// `[name, title, images, nsfw]`, most images first.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardInfo(pub String, pub String, pub i64, pub u8);

pub static BOARD_DIRECTORY: Lazy<Vec<BoardInfo>> =
    Lazy::new(|| serde_json::from_str(include_str!("../data/booru_org.json")).expect("data/booru_org.json"));

/// A board's key: "borg-{name}".
pub const BOARD_PREFIX: &str = "borg-";

/// A booru.org board name as typed ("name", "name.booru.org", or a link to
/// it): lower case letters, digits, `-` and `_`.
pub fn board_name(input: &str) -> Option<String> {
    let s = input.trim().to_lowercase();
    let s = s.split("://").last().unwrap_or(&s);
    let name = match s.split_once('/') {
        // booru.org/name/…
        Some(("booru.org" | "www.booru.org", rest)) => rest.split(['/', '?']).next().unwrap_or(""),
        Some((host, _)) => host.strip_suffix(".booru.org").unwrap_or(host),
        None => s.strip_suffix(".booru.org").unwrap_or(s),
    };
    (!name.is_empty()
        && !matches!(name, "www" | "img" | "thumbs" | "forum" | "blog")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
    .then(|| name.to_string())
}

/// Add these booru.org boards (names) to the boorus, if not there yet.
pub fn register_boards(names: &[String]) {
    let have = Booru::all();
    let mut add: Vec<Booru> = Vec::new();
    for n in names.iter().filter_map(|n| board_name(n)) {
        let key = format!("{BOARD_PREFIX}{n}");
        if have.iter().chain(&add).any(|b| b.key() == key) {
            continue;
        }
        let title = BOARD_DIRECTORY
            .iter()
            .find(|d| d.0 == n)
            .map(|d| d.1.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| n.clone());
        add.push(Booru(Box::leak(Box::new(BooruDef {
            key,
            label: title,
            family: Family::Gelbooru01,
            host: "booru.org".into(),
            other_hosts: Vec::new(),
            media_hosts: Vec::new(),
            api: Some(format!("https://booru.org/{n}")),
            pace_ms: 2000,
            needs_account: false,
            no_account: true,
            small_thumbs: false,
            user_label: None,
            key_help: None,
            browser_check: false,
            group: Some("booru.org".into()),
        }))));
    }
    if add.is_empty() {
        return;
    }
    let mut all = have.to_vec();
    all.extend(add);
    *REGISTRY.write() = Box::leak(all.into_boxed_slice());
}

/// A booru: a handle on its definition in `boorus.json`. Stored by its key.
#[derive(Clone, Copy)]
pub struct Booru(&'static BooruDef);

impl PartialEq for Booru {
    fn eq(&self, o: &Self) -> bool {
        self.0.key == o.0.key
    }
}
impl Eq for Booru {}
impl std::hash::Hash for Booru {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.0.key.hash(h)
    }
}
impl std::fmt::Debug for Booru {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.key)
    }
}
impl Serialize for Booru {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.0.key)
    }
}
impl<'de> Deserialize<'de> for Booru {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let k = String::deserialize(d)?;
        Booru::parse(&k).ok_or_else(|| serde::de::Error::custom(format!("unknown booru {k}")))
    }
}

impl Booru {
    /// Every booru, in `boorus.json`'s order.
    pub fn all() -> &'static [Booru] {
        *REGISTRY.read()
    }

    pub fn parse(key: &str) -> Option<Booru> {
        let find = || Booru::all().iter().copied().find(|b| b.key() == key);
        // A booru.org board taken out of Settings: its saved posts still read.
        find().or_else(|| {
            let name = key.strip_prefix(BOARD_PREFIX)?;
            register_boards(&[name.to_string()]);
            find()
        })
    }

    pub fn def(self) -> &'static BooruDef {
        self.0
    }

    pub fn key(self) -> &'static str {
        &self.0.key
    }

    pub fn family(self) -> Family {
        self.0.family
    }

    fn fam(self) -> &'static FamilyDef {
        &CATALOG.families.get(&self.0.family).expect("boorus.json: family").0
    }

    pub fn host(self) -> &'static str {
        &self.0.host
    }

    fn api_base(self) -> String {
        self.0.api.clone().unwrap_or_else(|| format!("https://{}", self.host()))
    }

    /// The booru's page for one of its posts.
    pub fn post_url(self, id: &str) -> String {
        self.fam().post_url.replace("{base}", &self.api_base()).replace("{host}", self.host()).replace("{id}", id)
    }

    /// Whether a URL is on a booru's hosts (or their subdomains): its
    /// thumbnails and files may be fetched.
    pub fn is_booru_host(url: &str) -> bool {
        Booru::for_url(url).is_some()
    }

    pub(crate) fn valid_media_url(url: &str) -> bool {
        url::Url::parse(url).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none()
                && Self::is_booru_host(u.as_str())
        })
    }

    /// The booru whose host (or file host) serves this URL.
    pub fn for_url(url: &str) -> Option<Booru> {
        let host = url.split("://").nth(1).and_then(|r| r.split(['/', '?', ':']).next()).unwrap_or("");
        // booru.org boards: booru.org/{name}/, {name}.booru.org, and their
        // pictures at img.booru.org/{name}/ and thumbs.booru.org/{name}/.
        if host == "booru.org" || host.ends_with(".booru.org") {
            let sub = host.strip_suffix(".booru.org").unwrap_or("");
            let name = if sub.is_empty() || matches!(sub, "www" | "img" | "thumbs") {
                url.split("://").nth(1).and_then(|r| r.split('/').nth(1)).unwrap_or("")
            } else {
                sub
            };
            let key = format!("{BOARD_PREFIX}{}", name.to_lowercase());
            return Booru::all().iter().copied().find(|b| b.key() == key);
        }
        Booru::all().iter().copied().find(|b| {
            let d = b.def();
            d.group.is_none()
                && std::iter::once(&d.host)
                    .chain(&d.other_hosts)
                    .chain(&d.media_hosts)
                    .any(|h| host == h || host.ends_with(&format!(".{h}")))
        })
    }

    /// Add what the booru's file servers expect, as gallery-dl sends it:
    /// the booru as Referer, and a browser User-Agent, except on Danbooru
    /// and e621, whose Cloudflare turns away a browser User-Agent that
    /// doesn't act like a browser (403) and wants the tool's own. Other
    /// URLs go out unchanged.
    pub fn file_request(req: reqwest::RequestBuilder, url: &str) -> reqwest::RequestBuilder {
        let Some(b) = Booru::for_url(url) else {
            return req;
        };
        // Passed its browser check: the check window's cookies and
        // User-Agent (its file host asks for the same clearance).
        if let Some((cookies, ua)) = crate::booru_check::session(b) {
            return req
                .header(reqwest::header::USER_AGENT, ua)
                .header(reqwest::header::COOKIE, cookies)
                .header(reqwest::header::REFERER, format!("https://{}/", b.host()));
        }
        let ua = match b.family() {
            Family::Danbooru | Family::E621 => crate::http::USER_AGENT,
            Family::Gelbooru | Family::Moebooru | Family::Shimmie | Family::Rule34us | Family::Rule34xyz | Family::Sankaku | Family::Gelbooru01 => {
                crate::filehosts::BROWSER_UA
            }
        };
        req.header(reqwest::header::USER_AGENT, ua)
            .header(reqwest::header::REFERER, format!("https://{}/", b.host()))
    }

    /// The booru's search page for these tags.
    pub fn search_url(self, tags: &str) -> String {
        let tags = match self.family() {
            Family::Shimmie => shimmie_tags(tags),
            // rule34.xyz/tag_one|tag_two
            Family::Rule34xyz => tags.split_whitespace().map(|t| urlencoding::encode(t).into_owned()).collect::<Vec<_>>().join("|"),
            _ => urlencoding::encode(tags).into_owned(),
        };
        self.fam().search_url.replace("{base}", &self.api_base()).replace("{host}", self.host()).replace("{tags}", &tags)
    }

    pub fn label(self) -> &'static str {
        &self.0.label
    }

    /// Its key as a download source.
    pub fn source_key(self) -> String {
        format!("booru-{}", self.key())
    }

    /// The booru a download source key names.
    pub fn from_source(source: &str) -> Option<Booru> {
        let key = source.strip_prefix("booru-")?;
        Booru::all().iter().copied().find(|b| b.key() == key)
    }

    /// Time between two requests.
    pub(crate) fn pace(self) -> Duration {
        Duration::from_millis(self.0.pace_ms)
    }

    /// Whether the API answers at all without an account.
    pub fn needs_account(self) -> bool {
        self.0.needs_account
    }

    pub(crate) fn valid_post_id(self, id: &str) -> bool {
        !id.is_empty() && id.bytes().all(|c| {
            if self.family() == Family::Sankaku { c.is_ascii_alphanumeric() } else { c.is_ascii_digit() }
        })
    }

    /// The booru post a URL points at, if it's one of these boorus'.
    pub fn from_post_url(url: &str) -> Option<(Booru, String)> {
        let u = url::Url::parse(url).ok()?;
        let host = u.host_str()?.trim_start_matches("www.");
        let b = if host == "booru.org" || host.ends_with(".booru.org") {
            Booru::for_url(url)?
        } else {
            Booru::all()
                .iter()
                .copied()
                .find(|b| b.0.group.is_none() && (b.host() == host || b.0.other_hosts.iter().any(|h| h == host)))?
        };
        let re = &CATALOG.families.get(&b.family())?.1;
        let path = match u.query() {
            Some(q) => format!("{}?{q}", u.path()),
            None => u.path().to_string(),
        };
        let id = re.captures(&path)?.get(1)?.as_str().to_string();
        b.valid_post_id(&id).then_some((b, id))
    }

    /// Booru rating → Hydrus `rating:` tag.
    fn rating(self, r: &str) -> Option<String> {
        self.fam().ratings.get(r).map(|r| format!("rating:{r}"))
    }
}

/// An account on a booru (raises its limits; Gelbooru and rule34.xxx need one).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct BooruAccount {
    pub enabled: bool,
    /// Danbooru/e621/Moebooru: the user name; Gelbooru/rule34.xxx: the user id.
    pub user: String,
    pub api_key: String,
    /// Cards show the booru's sample images (larger) instead of its
    /// thumbnails (boorus with tiny thumbnails).
    pub large_thumbs: bool,
    /// Left out of the MD5 lookups of downloaded files (searches only).
    pub skip_lookup: bool,
    /// This booru's posts with any of these tags are never downloaded (on
    /// top of the global and creators' blacklists).
    pub blocked_tags: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct BooruSettings {
    /// Look up downloaded files on the boorus that are on, in the background.
    pub lookup: bool,
    /// Add the booru posts' links and tags to the files in Hydrus.
    pub send_to_hydrus: bool,
    /// Per booru (by key): on/off and the account.
    pub sites: BTreeMap<String, BooruAccount>,
    /// Booru posts with any of these tags are never downloaded (for every
    /// creator; each creator can add their own).
    pub blocked_tags: Vec<String>,
    /// The boorus' order in the app (keys; the rest follow in
    /// `boorus.json`'s order).
    pub order: Vec<String>,
    /// The booru.org boards added (their names: booru.org/{name}/); each is
    /// a booru keyed "borg-{name}".
    pub booru_org: Vec<String>,
    /// Page through My creators' booru searches, then the whole galleries,
    /// slowly while the boorus are idle, to cache posts, MD5s and tags.
    pub cache_fill: bool,
    /// None means all eligible sites; an empty list means no sites.
    pub cache_fill_sites: Option<Vec<String>>,
    /// Look for exact copies of already-downloaded mismatches while idle.
    pub verify_mismatches: bool,
}

impl BooruSettings {
    pub fn account(&self, b: Booru) -> BooruAccount {
        let a = self.sites.get(b.key()).cloned().unwrap_or_default();
        // A booru that takes no account: an id or key saved before is not sent.
        if b.def().no_account {
            return BooruAccount {
                enabled: a.enabled,
                large_thumbs: a.large_thumbs,
                skip_lookup: a.skip_lookup,
                blocked_tags: a.blocked_tags,
                ..Default::default()
            };
        }
        a
    }

    /// Every booru, in the user's order.
    pub fn ordered(&self) -> Vec<Booru> {
        let rank = |b: &Booru| self.order.iter().position(|k| k == b.key()).unwrap_or(usize::MAX);
        let mut all = Booru::all().to_vec();
        all.sort_by_key(rank);
        all
    }

    /// The boorus that are on (and have the account they need).
    pub fn active(&self) -> Vec<Booru> {
        self.ordered()
            .into_iter()
            .filter(|&b| self.eligible_account(b).is_some())
            .collect()
    }

    fn cache_fill_allows(&self, b: Booru) -> bool {
        self.cache_fill_sites.as_ref().is_none_or(|sites| sites.iter().any(|key| key == b.key()))
    }

    pub(crate) fn cache_fill_active(&self) -> Vec<Booru> {
        self.active().into_iter().filter(|&b| self.cache_fill_allows(b)).collect()
    }

    pub(crate) fn cache_fill_account(&self, b: Booru) -> Option<BooruAccount> {
        if !self.cache_fill || !self.cache_fill_allows(b) {
            return None;
        }
        self.eligible_account(b)
    }

    fn eligible_account(&self, b: Booru) -> Option<BooruAccount> {
        let a = self.account(b);
        (a.enabled && (!b.needs_account() || (!a.user.is_empty() && !a.api_key.is_empty()))).then_some(a)
    }

    /// The boorus asked in MD5 lookups of downloaded files: those on, less
    /// the ones left out of them.
    pub fn lookup_active(&self) -> Vec<Booru> {
        self.active().into_iter().filter(|&b| !self.account(b).skip_lookup).collect()
    }
}

/// A post on a booru.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BooruPost {
    pub booru: Booru,
    pub id: String,
    pub url: String,
    pub md5: Option<String>,
    /// Hydrus style: lower case, spaces, `creator:`, `character:`,
    /// `series:`, `species:`, `meta:`, `rating:` namespaces.
    pub tags: Vec<String>,
    pub sources: Vec<String>,
    pub file_url: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    /// Found among the URLs Hydrus has for the file (no tags read).
    #[serde(default)]
    pub via_hydrus: bool,
    /// A thumbnail and a smaller copy (search results; not stored).
    #[serde(default)]
    pub preview_url: Option<String>,
    #[serde(default)]
    pub sample_url: Option<String>,
    /// Why the booru shows no file (Danbooru only): "banned" (taken down:
    /// the artist's request or DMCA), "deleted", or "level" (the account's
    /// level may not see it, e.g. a censored tag: Gold and above).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<String>,
    /// When it was posted (Unix seconds), where the booru's post ids aren't
    /// numbers (Sankaku): what orders its posts. Not stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
    /// The file's type ("video/mp4") where the list leaves the file out and
    /// it's fetched when wanted (Idol Complex). Not stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_type: Option<String>,
    /// The API left the file out, but the post's page shows a smaller copy
    /// (Danbooru's deleted and pending posts): its thumbnail is read there.
    /// The original isn't on the page, so these aren't downloaded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub page_file: bool,
}

/// Booru tag → Hydrus tag.
fn tag(ns: &str, t: &str) -> String {
    let t = t.trim().replace('_', " ").to_lowercase();
    if ns.is_empty() {
        t
    } else {
        format!("{ns}:{t}")
    }
}

/// A tag of a kind (looked up in `map`); None when the map drops that kind.
/// Kinds the map doesn't know stay unnamespaced.
fn tag_of(map: &NsMap, kind: Option<&str>, t: &str) -> Option<String> {
    match kind.and_then(|k| map.get(k)) {
        Some(None) => None,
        Some(Some(ns)) => Some(tag(ns, t)),
        None => Some(tag("", t)),
    }
}

/// Tags with a namespace first (creator, series, character, …), then the
/// rest, then the rating; the booru's own order within each.
fn ordered(mut tags: Vec<String>) -> Vec<String> {
    const RANK: [&str; 6] = ["creator", "series", "character", "species", "meta", "lore"];
    let rank = |t: &String| match t.split_once(':') {
        Some(("rating", _)) => RANK.len() + 1,
        Some((ns, _)) => RANK.iter().position(|r| *r == ns).unwrap_or(RANK.len()),
        None => RANK.len(),
    };
    tags.sort_by_key(rank);
    tags.dedup();
    tags
}

fn words<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a str> {
    v.get(key).and_then(Value::as_str).unwrap_or("").split_whitespace()
}

fn id_of(v: &Value) -> Option<String> {
    match v.get("id")? {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

fn int(v: &Value, k: &str) -> Option<i64> {
    v.get(k).and_then(|x| x.as_i64().or_else(|| x.as_str()?.parse().ok()))
}

fn text(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
}

fn sources_of(s: Option<String>) -> Vec<String> {
    s.map(|s| s.split_whitespace().map(str::to_string).collect()).unwrap_or_default()
}

/// Tag name → its kind, read from a tag API or a post page.
type Kinds = HashMap<String, String>;

/// Danbooru: `[{id, md5, tag_string_artist, …, rating, source, file_url}]`.
fn parse_danbooru(b: Booru, v: &Value) -> Option<BooruPost> {
    let p = v.as_array().and_then(|a| a.first()).unwrap_or(v);
    let id = id_of(p)?;
    let mut tags: Vec<String> = Vec::new();
    for (field, ns) in &b.fam().tag_fields {
        let Some(ns) = ns else { continue };
        tags.extend(words(p, field).map(|t| tag(ns, t)));
    }
    tags.extend(text(p, "rating").and_then(|r| b.rating(&r)));
    Some(BooruPost {
        booru: b,
        url: b.post_url(&id),
        id,
        md5: text(p, "md5"),
        tags: ordered(tags),
        sources: sources_of(text(p, "source")),
        file_url: text(p, "file_url"),
        width: int(p, "image_width"),
        height: int(p, "image_height"),
        via_hydrus: false,
        preview_url: p
            .pointer("/media_asset/variants")
            .and_then(Value::as_array)
            .and_then(|vs| vs.iter().find(|x| text(x, "type").as_deref() == Some("360x360")))
            .and_then(|x| text(x, "url"))
            .or_else(|| text(p, "preview_file_url")),
        sample_url: text(p, "large_file_url"),
        hidden: text(p, "file_url").is_none().then(|| {
            let yes = |k: &str| p.get(k).and_then(Value::as_bool) == Some(true);
            if yes("is_banned") {
                "banned"
            } else if yes("is_deleted") {
                "deleted"
            } else if yes("is_pending") {
                "pending"
            } else {
                "level"
            }
            .to_string()
        }),
        created: None,
        // Its file is still up (the page shows it): not taken down, and
        // the media asset is public where the API says.
        page_file: text(p, "file_url").is_none()
            && p.get("is_banned").and_then(Value::as_bool) != Some(true)
            && (p.get("is_deleted").and_then(Value::as_bool) == Some(true) || p.get("is_pending").and_then(Value::as_bool) == Some(true))
            && p.pointer("/media_asset/is_public").and_then(Value::as_bool) != Some(false),
        file_type: None,
    })
}

/// A Danbooru post page: the original file (`data-file-url`, else the
/// download link), if it's still there (a deleted post may keep only its
/// sample), its MD5 (the file's name), and a picture for the thumbnail
/// (`data-preview-file-url`, the shown picture, or `og:image`).
fn parse_danbooru_page(html: &str) -> (Option<String>, Option<String>, Option<String>) {
    static ATTR: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r#"data-(file-url|preview-file-url)="([^"]+)""#).unwrap());
    static DOWNLOAD: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r#"<a [^>]*download="[^"]*"[^>]*href="([^"]+)""#).unwrap());
    static IMAGE: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r#"<(?:img|video)\b[^>]*\bid="image"[^>]*>"#).unwrap());
    static SRC: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"\bsrc="([^"]+)""#).unwrap());
    static OG: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"<meta property="og:image" content="([^"]+)""#).unwrap());
    let web = |u: String| u.starts_with("http").then_some(u);
    let mut file = None;
    let mut preview = None;
    for c in ATTR.captures_iter(html) {
        match &c[1] {
            "file-url" if file.is_none() => file = web(unescape(&c[2])),
            "preview-file-url" if preview.is_none() => preview = web(unescape(&c[2])),
            _ => {}
        }
    }
    let file = file.or_else(|| DOWNLOAD.captures(html).and_then(|c| web(unescape(&c[1]))));
    let preview = preview
        .or_else(|| IMAGE.find(html).and_then(|m| SRC.captures(m.as_str())).and_then(|c| web(unescape(&c[1]))))
        .or_else(|| OG.captures(html).and_then(|c| web(unescape(&c[1]))));
    let md5 = file
        .as_deref()
        .and_then(|f| f.split(['?', '#']).next())
        .and_then(|u| u.rsplit('/').next())
        .and_then(|n| n.split('.').next())
        .filter(|n| n.len() == 32 && n.chars().all(|c| c.is_ascii_hexdigit()))
        .map(|n| n.to_ascii_lowercase());
    (file, md5, preview)
}

/// Gelbooru 0.2: `{"post": [...]}` (gelbooru.com) or `[...]` (rule34.xxx,
/// safebooru.org); an empty answer when nothing matches. `kinds` from the
/// tag API (`tagTypes`) or, failing that, the post page (`pageTagTypes`).
fn parse_gelbooru(b: Booru, v: &Value, kinds: &Kinds, map: &NsMap) -> Option<BooruPost> {
    let list = v.get("post").unwrap_or(v);
    let p = list.as_array().and_then(|a| a.first()).or_else(|| list.is_object().then_some(list))?;
    let id = id_of(p)?;
    let mut tags: Vec<String> = words(p, "tags").filter_map(|t| tag_of(map, kinds.get(t).map(String::as_str), t)).collect();
    tags.extend(text(p, "rating").and_then(|r| b.rating(&r)));
    Some(BooruPost {
        page_file: false,
        booru: b,
        url: b.post_url(&id),
        id,
        md5: text(p, "md5").or_else(|| text(p, "hash")),
        tags: ordered(tags),
        sources: sources_of(text(p, "source")),
        // tbib.org leaves the links out: they follow from the folder and name.
        file_url: text(p, "file_url").or_else(|| gelbooru_link(b, p, "images", "")),
        width: int(p, "width"),
        height: int(p, "height"),
        via_hydrus: false,
        preview_url: text(p, "preview_url").or_else(|| gelbooru_link(b, p, "thumbnails", "thumbnail_")),
        // tbib.org: "sample": true when there is one, at samples/…/sample_{name}.jpg.
        sample_url: text(p, "sample_url").or_else(|| {
            p.get("sample")
                .is_some_and(|s| s.as_bool() == Some(true) || s.as_i64() == Some(1))
                .then(|| gelbooru_link(b, p, "samples", "sample_"))
                .flatten()
        }),
        hidden: None,
        created: None,
        file_type: None,
    })
}

/// `https://{host}/{dir}/{directory}/{prefix}{image}` (a thumbnail is a .jpg).
fn gelbooru_link(b: Booru, p: &Value, dir: &str, prefix: &str) -> Option<String> {
    let folder = text(p, "directory").or_else(|| int(p, "directory").map(|d| d.to_string()))?;
    let image = text(p, "image")?;
    let name = if prefix.is_empty() {
        image
    } else {
        format!("{}.jpg", image.rsplit_once('.').map(|(s, _)| s).unwrap_or(&image))
    };
    Some(format!("https://{}/{dir}/{folder}/{prefix}{name}", b.host()))
}

/// e621: `{"posts": [{id, file: {md5, url, width, height}, tags: {artist: [], …}}]}`,
/// or the newer `[{id, files: {meta: {md5}, original: {url, width, height}}, tags}]`
/// with tags grouped (`mode=extended`) or flat (kinds from the tag API).
fn parse_e621(b: Booru, v: &Value, kinds: &Kinds) -> Option<BooruPost> {
    let p = v
        .get("posts")
        .unwrap_or(v)
        .as_array()
        .and_then(|a| a.first())
        .or_else(|| v.get("post"))
        .or_else(|| v.is_object().then_some(v).filter(|o| o.get("id").is_some()))?;
    let id = id_of(p)?;
    let fam = b.fam();
    let t = p.get("tags");
    let mut tags = Vec::new();
    if let Some(flat) = t.and_then(Value::as_array) {
        tags.extend(
            flat.iter()
                .filter_map(Value::as_str)
                .filter_map(|x| tag_of(&fam.tag_categories, kinds.get(x).map(String::as_str), x)),
        );
    } else if let Some(groups) = t.and_then(Value::as_object) {
        for (group, list) in groups {
            for x in list.as_array().into_iter().flatten().filter_map(Value::as_str) {
                tags.extend(tag_of(&fam.tag_groups, Some(group), x));
            }
        }
    }
    tags.extend(text(p, "rating").and_then(|r| b.rating(&r)));
    let files = p.get("files");
    let file = p.get("file").or_else(|| files.and_then(|f| f.get("original")));
    let md5 = p
        .get("file")
        .and_then(|f| text(f, "md5"))
        .or_else(|| files.and_then(|f| f.get("meta")).and_then(|m| text(m, "md5")));
    Some(BooruPost {
        page_file: false,
        booru: b,
        url: b.post_url(&id),
        id,
        md5,
        tags: ordered(tags),
        sources: p
            .get("sources")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default(),
        file_url: file.and_then(|f| text(f, "url")),
        width: file.and_then(|f| int(f, "width")),
        height: file.and_then(|f| int(f, "height")),
        via_hydrus: false,
        preview_url: p
            .get("preview")
            .and_then(|x| text(x, "url"))
            .or_else(|| files.and_then(|f| f.get("preview")).and_then(|x| text(x, "jpg"))),
        sample_url: p
            .get("sample")
            .and_then(|x| text(x, "url"))
            .or_else(|| files.and_then(|f| f.get("sample")).and_then(|x| text(x, "jpg"))),
        hidden: None,
        created: None,
        file_type: None,
    })
}

/// Moebooru: `[{id, md5, tags, rating, source, file_url, width, height}]`;
/// `kinds` from the post page.
fn parse_moebooru(b: Booru, v: &Value, kinds: &Kinds) -> Option<BooruPost> {
    let p = v.as_array().and_then(|a| a.first())?;
    let id = id_of(p)?;
    let map = &b.fam().page_tag_types;
    let mut tags: Vec<String> = words(p, "tags").filter_map(|t| tag_of(map, kinds.get(t).map(String::as_str), t)).collect();
    tags.extend(text(p, "rating").and_then(|r| b.rating(&r)));
    Some(BooruPost {
        page_file: false,
        booru: b,
        url: b.post_url(&id),
        id,
        md5: text(p, "md5"),
        tags: ordered(tags),
        sources: sources_of(text(p, "source")),
        file_url: text(p, "file_url"),
        width: int(p, "width"),
        height: int(p, "height"),
        via_hydrus: false,
        preview_url: text(p, "preview_url"),
        sample_url: text(p, "sample_url"),
        hidden: None,
        created: None,
        file_type: None,
    })
}

/// Advance the exclusive upper ID limit without discarding a lower ID limit.
fn rule34us_page_query(search: &str, before: i64) -> String {
    let mut upper = before;
    let mut upper_position = None;
    let mut terms = Vec::new();
    for term in search.split_whitespace() {
        if let Some(bound) = term.strip_prefix("id:<").and_then(|n| n.parse::<i64>().ok()) {
            upper = upper.min(bound);
            upper_position.get_or_insert(terms.len());
        } else {
            terms.push(term);
        }
    }
    let limit = format!("id:<{upper}");
    terms.insert(upper_position.unwrap_or(terms.len()), &limit);
    terms.join(" ")
}

#[test]
fn rule34us_range_pagination_keeps_lower_and_tightens_upper() {
    assert_eq!(rule34us_page_query("id:<1303 id:1299>", 1301), "id:<1301 id:1299>");
    assert_eq!(rule34us_page_query("id:<1303 id:1299>", 1400), "id:<1303 id:1299>");
    assert_eq!(rule34us_page_query("artist_tag", 1301), "artist_tag id:<1301");
}

/// Shimmie2 search terms in a path: each one encoded, joined by `+`.
fn shimmie_tags(search: &str) -> String {
    search.split_whitespace().map(|t| urlencoding::encode(t).into_owned()).collect::<Vec<_>>().join("+")
}

fn unescape(s: &str) -> String {
    s.replace("&amp;", "&").replace("&#039;", "'").replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">")
}

fn shimmie_ext(mime: &str) -> &'static str {
    match mime {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "image/avif" => "avif",
        _ => "jpg",
    }
}

/// A Shimmie2 post page (`/post/view/{id}`): its tags (no kinds on
/// rule34hentai), file, size and rating.
fn parse_shimmie_view(b: Booru, html: &str) -> Option<BooruPost> {
    shimmie_view(b, html).or_else(|| parse_paheal_view(b, html))
}

fn shimmie_view(b: Booru, html: &str) -> Option<BooruPost> {
    static ID: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r#"<title>\s*Post (\d+)|name=['"]image_id['"] value=['"](\d+)"#).unwrap());
    static FILE: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r#"(?:https?://[^/'" ]+)?/_images/([0-9a-fA-F]{32})/[^'" >]+"#).unwrap());
    static TAG: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r#"class=['"]tag_name['"][^>]*href=['"][^'"]*/post/list/([^/'"]+)/1['"]"#).unwrap());
    static WH: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r#"id=['"]main_image['"][^>]*data-width=['"](\d+)['"][^>]*data-height=['"](\d+)"#).unwrap());
    static RATING: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r"<th>Rating</th>\s*<td>\s*([A-Za-z]+)").unwrap());
    let c = ID.captures(html)?;
    let id = c.get(1).or_else(|| c.get(2))?.as_str().to_string();
    let file = FILE.captures(html)?;
    let md5 = file[1].to_ascii_lowercase();
    let path = file[0].to_string();
    let file_url = if path.starts_with('/') { format!("https://{}{path}", b.host()) } else { path.replacen("http://", "https://", 1) };
    let mut tags: Vec<String> = Vec::new();
    for t in TAG.captures_iter(html) {
        let raw = urlencoding::decode(&t[1].replace('+', " ")).map(|x| x.into_owned()).unwrap_or_else(|_| t[1].to_string());
        let t = tag("", &unescape(&raw));
        if !t.is_empty() && !tags.contains(&t) {
            tags.push(t);
        }
    }
    if let Some(r) = RATING.captures(html) {
        tags.extend(b.rating(&r[1].to_ascii_lowercase()));
    }
    let (width, height) = WH
        .captures(html)
        .map(|c| (c[1].parse().ok(), c[2].parse().ok()))
        .unwrap_or((None, None));
    Some(BooruPost {
        page_file: false,
        booru: b,
        url: b.post_url(&id),
        id,
        preview_url: Some(format!("https://{}/_thumbs/{md5}/thumb.jpg", b.host())),
        md5: Some(md5),
        tags: ordered(tags),
        sources: Vec::new(),
        file_url: Some(file_url),
        width,
        height,
        via_hydrus: false,
        sample_url: None,
        hidden: None,
        created: None,
        file_type: None,
    })
}

/// A Shimmie2 post list (`/post/list/{tags}/{page}`): the thumbnails carry
/// the post id, tags, size, type and MD5 (in the thumbnail's path); the
/// file is at `/_images/{md5}/{id}.{ext}` (the name after the MD5 is free).
fn parse_shimmie_list(b: Booru, html: &str) -> Vec<BooruPost> {
    let out = shimmie_list(b, html);
    if out.is_empty() {
        parse_paheal_list(b, html)
    } else {
        out
    }
}

/// rule34.paheal.net's Shimmie theme: each thumbnail's title is
/// "tags\nWxH[, N.Ns] // size // ext\ndate", and its "File Only" link is
/// the file on paheal's CDN, named by its MD5 with no extension (the
/// extension rides in the URL's fragment, which isn't sent).
fn parse_paheal_list(b: Booru, html: &str) -> Vec<BooruPost> {
    static SRC: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"\ssrc=['"]([^'"]+)['"]"#).unwrap());
    static TITLE: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"\stitle=['"]([^'"]*)['"]"#).unwrap());
    static HREF: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"<a\s[^>]*href=['"]([^'"]+)['"][^>]*>\s*(?:File|Image)\s+Only"#).unwrap());
    let start = html.find("id='image-list'").or_else(|| html.find("id=\"image-list\"")).unwrap_or(0);
    let mut out: Vec<BooruPost> = Vec::new();
    for chunk in html[start..].split("<img id='thumb_").skip(1) {
        let chunk = chunk.split("<img id='thumb_").next().unwrap_or(chunk);
        let Some((id, rest)) = chunk.split_once('\'') else { continue };
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) || out.iter().any(|p| p.id == id) {
            continue;
        }
        let tag_end = rest.find('>').unwrap_or(rest.len());
        let img = &rest[..tag_end];
        let Some(title) = TITLE.captures(img).map(|c| unescape(&c[1])) else { continue };
        let Some(href) = HREF.captures(rest).map(|c| unescape(&c[1])) else { continue };
        let mut lines = title.lines();
        let tags: Vec<String> = lines.next().unwrap_or("").split_whitespace().map(|t| tag("", t)).collect();
        let (width, height, ext) = paheal_info(lines.next().unwrap_or(""));
        let preview = SRC.captures(img).map(|c| absolute(b, &unescape(&c[1])));
        out.push(paheal_post(b, id.to_string(), &href, tags, width, height, ext, preview));
    }
    out
}

/// "WxH[, N.Ns] // size // ext" → width, height, extension.
fn paheal_info(s: &str) -> (Option<i64>, Option<i64>, Option<String>) {
    let mut parts = s.split(" // ");
    let dims = parts.next().unwrap_or("");
    let ext = parts.nth(1).map(|e| e.trim().to_ascii_lowercase()).filter(|e| !e.is_empty() && e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()));
    let (w, h) = dims.split_once('x').unwrap_or(("", ""));
    let h = h.split(',').next().unwrap_or("");
    (w.trim().parse().ok(), h.trim().parse().ok(), ext)
}

fn absolute(b: Booru, url: &str) -> String {
    if url.starts_with("//") {
        format!("https:{url}")
    } else if url.starts_with('/') {
        format!("https://{}{url}", b.host())
    } else {
        url.replacen("http://", "https://", 1)
    }
}

#[allow(clippy::too_many_arguments)]
fn paheal_post(b: Booru, id: String, href: &str, tags: Vec<String>, width: Option<i64>, height: Option<i64>, ext: Option<String>, preview: Option<String>) -> BooruPost {
    let file = absolute(b, href.split('#').next().unwrap_or(href));
    let name = file.split('?').next().unwrap_or(&file).rsplit('/').next().unwrap_or("");
    let md5 = name.split('.').next().unwrap_or("").to_ascii_lowercase();
    let md5 = (md5.len() == 32 && md5.chars().all(|c| c.is_ascii_hexdigit())).then_some(md5);
    // No samples on paheal: "Larger thumbnails" shows the picture itself
    // (not a video's).
    let video = ext.as_deref().is_some_and(|e| matches!(e, "mp4" | "webm" | "mkv" | "mov" | "m4v" | "swf"));
    // The extension, where the name has none, in the fragment.
    let file_url = match ext {
        Some(e) if !name.contains('.') => format!("{file}#.{e}"),
        _ => file,
    };
    let sample_url = (!video).then(|| file_url.clone());
    BooruPost {
        page_file: false,
        booru: b,
        url: b.post_url(&id),
        id,
        preview_url: preview,
        md5,
        tags: ordered(tags),
        sources: Vec::new(),
        file_url: Some(file_url),
        width,
        height,
        via_hydrus: false,
        sample_url,
        hidden: None,
        created: None,
        file_type: None,
    }
}

/// A paheal post page: the file is the main image's (or video's) source,
/// "Info" has the size and extension, the tags are its tag links (or the
/// title's).
fn parse_paheal_view(b: Booru, html: &str) -> Option<BooruPost> {
    static ID: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r#"name=['"]image_id['"] value=['"](\d+)|<title>\s*Post (\d+)|/post/view/(\d+)"#).unwrap());
    static MAIN: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r#"id=['"]main_image['"][^>]*?\ssrc=['"]([^'"]+)['"]|id=['"]main_image['"][\s\S]{0,400}?<source[^>]*\ssrc=['"]([^'"]+)['"]"#).unwrap());
    static INFO: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r"Info</th>\s*<td>([^<]+)<").unwrap());
    static TAG: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r#"class=['"]tag_name['"][^>]*href=['"][^'"]*/post/list/([^/'"]+)/1['"]"#).unwrap());
    static TITLE: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r"<title>[^<:]*:\s*([^<]*)</title>").unwrap());
    static MEDIA_TAGS: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r#"id=['"]shm_post_media['"][^>]*\sdata-tags=['"]([^'"]*)['"]"#).unwrap());
    let m = MAIN.captures(html)?;
    let src = unescape(m.get(1).or_else(|| m.get(2))?.as_str());
    let c = ID.captures(html)?;
    let id = c.get(1).or_else(|| c.get(2)).or_else(|| c.get(3))?.as_str().to_string();
    let mut tags: Vec<String> = Vec::new();
    for t in TAG.captures_iter(html) {
        let raw = urlencoding::decode(&t[1].replace('+', " ")).map(|x| x.into_owned()).unwrap_or_else(|_| t[1].to_string());
        let t = tag("", &unescape(&raw));
        if !t.is_empty() && !tags.contains(&t) {
            tags.push(t);
        }
    }
    if tags.is_empty() {
        if let Some(t) = MEDIA_TAGS.captures(html) {
            tags = unescape(&t[1]).split_whitespace().map(|t| tag("", t)).collect();
        }
    }
    if tags.is_empty() {
        if let Some(t) = TITLE.captures(html) {
            tags = unescape(&t[1]).split_whitespace().map(|t| tag("", t)).collect();
        }
    }
    let (width, height, ext) = INFO.captures(html).map(|c| paheal_info(&unescape(&c[1]))).unwrap_or((None, None, None));
    let video = ext.as_deref().is_some_and(|e| matches!(e, "mp4" | "webm" | "mkv" | "mov" | "m4v"));
    let post = paheal_post(b, id, &src, ordered(tags), width, height, ext, None);
    // A video's thumbnail is on paheal's thumbnail server under its MD5,
    // as in the lists ("r34t.paheal.net/11/ef/11ef…").
    let preview = if video {
        post.md5.as_deref().map(|m| format!("https://r34t.paheal.net/{}/{}/{m}", &m[..2], &m[2..4]))
    } else {
        post.file_url.clone()
    };
    Some(BooruPost { preview_url: preview, ..post })
}

fn shimmie_list(b: Booru, html: &str) -> Vec<BooruPost> {
    static THUMB: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r#"<a\s[^>]*class=['"][^'"]*shm-thumb[^'"]*['"][^>]*>\s*<img[^>]*src=['"][^'"]*/_thumbs/([0-9a-fA-F]{32})/"#).unwrap()
    });
    static ATTR: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"data-([a-z-]+)=['"]([^'"]*)['"]"#).unwrap());
    let mut out = Vec::new();
    for c in THUMB.captures_iter(html) {
        let a: HashMap<&str, String> = ATTR
            .captures_iter(c.get(0).map(|m| m.as_str()).unwrap_or(""))
            .map(|x| (x.get(1).unwrap().as_str(), unescape(&x[2])))
            .collect();
        let Some(id) = a.get("post-id").filter(|i| i.chars().all(|c| c.is_ascii_digit()) && !i.is_empty()).cloned() else { continue };
        if out.iter().any(|p: &BooruPost| p.id == id) {
            continue;
        }
        let md5 = c[1].to_ascii_lowercase();
        let ext = shimmie_ext(a.get("mime").map(String::as_str).unwrap_or(""));
        let tags: Vec<String> = a
            .get("tags")
            .map(|t| t.split_whitespace().map(|t| tag("", t)).collect())
            .unwrap_or_default();
        out.push(BooruPost {
            page_file: false,
            booru: b,
            url: b.post_url(&id),
            file_url: Some(format!("https://{}/_images/{md5}/{id}.{ext}", b.host())),
            preview_url: Some(format!("https://{}/_thumbs/{md5}/thumb.jpg", b.host())),
            id,
            md5: Some(md5),
            tags: ordered(tags),
            sources: Vec::new(),
            width: a.get("width").and_then(|w| w.parse().ok()),
            height: a.get("height").and_then(|h| h.parse().ok()),
            via_hydrus: false,
            sample_url: None,
            hidden: None,
            created: None,
            file_type: None,
        });
    }
    out
}

/// When each booru may be asked next, and until when it's resting (rate
/// limited or refusing the account).
static NEXT: Lazy<Mutex<HashMap<Booru, Instant>>> = Lazy::new(Default::default);

// Ordinary booru calls have priority over an idle hash check.
static REQUESTS: Lazy<Mutex<HashMap<Booru, (usize, Instant)>>> = Lazy::new(Default::default);
tokio::task_local! { static VERIFYING: (); }

struct ForegroundRequest(Booru);
impl ForegroundRequest {
    fn start(b: Booru) -> Option<Self> {
        if VERIFYING.try_with(|_| ()).is_ok() { return None; }
        let mut all = REQUESTS.lock();
        let entry = all.entry(b).or_insert((0, Instant::now()));
        entry.0 += 1;
        Some(Self(b))
    }
}
impl Drop for ForegroundRequest {
    fn drop(&mut self) {
        if let Some(entry) = REQUESTS.lock().get_mut(&self.0) {
            entry.0 -= 1;
            entry.1 = Instant::now();
        }
    }
}

pub(crate) const HASH_MISMATCH_TAG: &str = "stashddl:booru md5 mismatch";

/// Match the stored bytes, not merely a newer copy of the same post.
pub(crate) fn stored_hash_mismatch(conn: &r2d2_sqlite::rusqlite::Connection, id: i64) -> bool {
    conn.prepare_cached(
        "SELECT EXISTS (
            SELECT 1 FROM library_files f CROSS JOIN booru_posts b ON b.sha256 = f.sha256
            WHERE f.id = ?1 AND f.md5 IS NOT NULL AND b.md5 IS NOT NULL AND b.md5 != f.md5
        )",
    ).and_then(|mut st| st.query_row([id], |r| r.get(0))).unwrap_or(false)
}

pub(crate) fn idle_for(b: Booru, duration: Duration) -> bool {
    !REQUESTS.lock().get(&b).is_some_and(|(active, at)| *active != 0 || at.elapsed() < duration)
}

/// Resolve the saved candidate ID, not a search hit or a stale CDN link.
pub(crate) async fn verification_post(
    http: &crate::http::Http, b: Booru, acct: &BooruAccount, id: &str,
) -> Result<Option<BooruPost>> {
    VERIFYING.scope((), post_by_id(http, b, acct, id)).await
}

/// Resolve an exact post on demand (e.g. a shared cache row without a URL).
pub(crate) async fn post_by_id(
    http: &crate::http::Http, b: Booru, acct: &BooruAccount, id: &str,
) -> Result<Option<BooruPost>> {
    if !b.valid_post_id(id) {
        return Ok(None);
    }
    Ok(Box::pin(search_posts(http, b, acct, &format!("id:{id}"), None)).await?.0
        .into_iter().find(|p| p.id == id))
}

/// Resolve a single explicit Browse post with no gallery request where the
/// provider has its own post endpoint. Other boards keep their exact-ID
/// adapter; all answers are checked against the requested ID.
async fn browse_exact_post(http: &crate::http::Http, b: Booru, acct: &BooruAccount, id: &str) -> Result<Option<BooruPost>> {
    if !b.valid_post_id(id) { return Err(Error::other("Invalid post ID for this Booru.")); }
    let base = b.api_base();
    let p = match b.family() {
        Family::Danbooru if b.key() == "danbooru" => {
            let v = get(http, b, acct, &format!("{base}/posts/{id}.json"), &[]).await?;
            Some(parse_danbooru(b, &v).ok_or_else(|| Error::other("The site did not return a valid post."))?)
        }
        Family::E621 => {
            let v = get(http, b, acct, &format!("{base}/posts/{id}.json"), &[]).await?;
            Some(parse_e621(b, &v, &HashMap::new()).ok_or_else(|| Error::other("The site did not return a valid post."))?)
        }
        Family::Shimmie => {
            let v = get(http, b, acct, &b.post_url(id), &[]).await?;
            if v.is_null() { return Ok(None); }
            Some(v.as_str().and_then(|html| parse_shimmie_view(b, html))
                .ok_or_else(|| Error::other("The site did not return a valid post page."))?)
        }
        _ => {
            let (posts, next) = search_posts(http, b, acct, &format!("id:{id}"), None).await?;
            let empty = posts.is_empty() && next.is_none();
            let found = posts.into_iter().find(|p| p.id == id);
            if found.is_none() && !empty {
                return Err(Error::other("The site did not return the requested post ID."));
            }
            found
        }
    };
    if p.as_ref().is_some_and(|p| p.id != id) {
        return Err(Error::other("The site returned a different post ID."));
    }
    Ok(p)
}

/// Wait for the booru's turn.
async fn turn(b: Booru) {
    loop {
        let wait = {
            let mut next = NEXT.lock();
            let now = Instant::now();
            let at = next.get(&b).copied().unwrap_or(now);
            if at <= now {
                next.insert(b, now + b.pace());
                None
            } else {
                Some(at - now)
            }
        };
        match wait {
            None => return,
            Some(d) => tokio::time::sleep(d).await,
        }
    }
}

/// Why each booru is resting (the answer that made it rest).
static WHY: Lazy<Mutex<HashMap<Booru, String>>> = Lazy::new(Default::default);

/// A booru whose browser check needs the user (a captcha): it rests until
/// they pass it (the window's end lifts the rest).
pub fn wait_for_check(b: Booru) {
    rest(
        b,
        Duration::from_secs(24 * 60 * 60),
        &format!("{} needs you to pass its browser check (e.g. a captcha): use Open browser check when you have a moment", b.host()),
    );
}

pub(crate) fn rest(b: Booru, d: Duration, why: &str) {
    NEXT.lock().insert(b, Instant::now() + d);
    WHY.lock().insert(b, why.to_string());
}

/// "{host} is resting (N more minutes): {why}".
fn resting_text(b: Booru) -> String {
    let left = NEXT
        .lock()
        .get(&b)
        .map(|at| at.saturating_duration_since(Instant::now()).as_secs().div_ceil(60))
        .unwrap_or(0);
    let why = WHY
        .lock()
        .get(&b)
        .cloned()
        .unwrap_or_else(|| "rate limited, or it refused the account".into());
    format!(
        "{} is resting for {left} more minute{}. Its last answer: {why}",
        b.host(),
        if left == 1 { "" } else { "s" }
    )
}

/// The user passed the booru's browser check: ask it again at once.
pub(crate) fn stop_resting(b: Booru) {
    NEXT.lock().remove(&b);
    WHY.lock().remove(&b);
}

/// Whether a booru is resting longer than its pace.
pub(crate) fn is_resting(b: Booru) -> bool {
    resting(b)
}

fn resting(b: Booru) -> bool {
    NEXT.lock().get(&b).is_some_and(|at| *at > Instant::now() + Duration::from_secs(5))
}

/// rule34.us post lists (`index.php?r=posts/index&q=…`): per thumbnail
/// the post id, the MD5 (in the thumbnail's path) and the tags (no kinds);
/// a blue border marks a video. The file's type is only on the post page,
/// so the file is read from there when it's downloaded.
fn parse_r34us_list(b: Booru, html: &str) -> Vec<BooruPost> {
    static THUMB: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r#"<a id="(\d+)"[^>]*>\s*<img\s+src="([^"]*/thumbnails/[0-9a-f]{2}/[0-9a-f]{2}/thumbnail_([0-9a-fA-F]{32})\.\w+)"[^>]*?title="([^"]*)""#).unwrap()
    });
    THUMB
        .captures_iter(html)
        .map(|c| {
            let id = c[1].to_string();
            let tags = unescape(&c[4]).split(", ").map(|t| tag("", t)).filter(|t| !t.is_empty()).collect();
            BooruPost {
                page_file: false,
                booru: b,
                url: b.post_url(&id),
                id,
                md5: Some(c[3].to_ascii_lowercase()),
                tags: ordered(tags),
                sources: Vec::new(),
                file_url: None,
                width: None,
                height: None,
                via_hydrus: false,
                preview_url: Some(c[2].to_string()),
                sample_url: None,
                hidden: None,
                created: None,
                file_type: None,
            }
        })
        .collect()
}

/// A rule34.us post page: the file (a video's MP4 first), its size and the
/// tags with their kinds.
fn parse_r34us_view(b: Booru, id: &str, html: &str) -> Option<BooruPost> {
    static FILE: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r#"https://[a-z0-9.-]*rule34\.us/images/([0-9a-f]{2})/([0-9a-f]{2})/([0-9a-fA-F]{32})\.(\w+)"#).unwrap()
    });
    static TAG: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r#"<li class="([^-"]+)-tag"[^>]*><a href="[^"]*[;&]q=([^"&]+)""#).unwrap());
    static SIZE: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r"Size: (\d+)w x (\d+)h").unwrap());
    let f = FILE.captures(html)?;
    let md5 = f[3].to_ascii_lowercase();
    let file_url = f[0].replace("//video-cdn1.", "//video.");
    let map = &b.fam().page_tag_types;
    let mut tags: Vec<String> = Vec::new();
    for t in TAG.captures_iter(html) {
        let name = urlencoding::decode(&t[2]).map(|n| n.into_owned()).unwrap_or_else(|_| t[2].to_string());
        if let Some(t) = tag_of(map, Some(&t[1]), &unescape(&name)) {
            if !t.is_empty() && !tags.contains(&t) {
                tags.push(t);
            }
        }
    }
    let (width, height) = SIZE.captures(html).map(|c| (c[1].parse().ok(), c[2].parse().ok())).unwrap_or((None, None));
    Some(BooruPost {
        page_file: false,
        booru: b,
        url: b.post_url(id),
        id: id.to_string(),
        preview_url: Some(format!("https://img2.rule34.us/thumbnails/{}/{}/thumbnail_{md5}.jpg", &f[1], &f[2])),
        md5: Some(md5),
        tags: ordered(tags),
        sources: Vec::new(),
        file_url: Some(file_url),
        width,
        height,
        via_hydrus: false,
        sample_url: None,
        hidden: None,
        created: None,
        file_type: None,
    })
}

/// A booru.org (Gelbooru 0.1) list page: ids, thumbnails, and the tags and
/// rating in the thumbnails' titles. The file is on the post page.
fn parse_g01_list(b: Booru, html: &str) -> Vec<BooruPost> {
    static THUMB: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r#"<span class="thumb"><a id="p(\d+)"[^>]*>\s*<img src="([^"]+)"[^>]*?title="([^"]*)""#).unwrap()
    });
    THUMB
        .captures_iter(html)
        .map(|c| {
            let id = c[1].to_string();
            let mut tags: Vec<String> = Vec::new();
            for t in unescape(&c[3]).split_whitespace() {
                if let Some(r) = t.strip_prefix("rating:") {
                    tags.extend(b.rating(&r.to_lowercase()));
                } else if !t.starts_with("score:") {
                    let t = tag("", t);
                    if !t.is_empty() && !tags.contains(&t) {
                        tags.push(t);
                    }
                }
            }
            BooruPost {
                page_file: false,
                booru: b,
                url: b.post_url(&id),
                id,
                md5: None,
                tags: ordered(tags),
                sources: Vec::new(),
                file_url: None,
                width: None,
                height: None,
                via_hydrus: false,
                preview_url: Some(unescape(&c[2])),
                sample_url: None,
                hidden: None,
                created: None,
                file_type: None,
            }
        })
        .collect()
}

/// A booru.org (Gelbooru 0.1) post page: the file, tags, rating, size and
/// source.
fn parse_g01_view(b: Booru, id: &str, html: &str) -> Option<BooruPost> {
    static FILE: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"<img alt="img" src="([^"]+)""#).unwrap());
    static TAGS: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"<textarea id="tags"[^>]*>([^<]*)<"#).unwrap());
    static FIELD: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r"(?m)^\s*(Size|Source|Rating): *([^<\n]*?) *<").unwrap());
    let file_url = unescape(&FILE.captures(html)?[1]);
    let mut tags: Vec<String> = Vec::new();
    for t in TAGS.captures(html).map(|c| unescape(&c[1])).unwrap_or_default().split_whitespace() {
        let t = tag("", t);
        if !t.is_empty() && !tags.contains(&t) {
            tags.push(t);
        }
    }
    let (mut width, mut height, mut sources) = (None, None, Vec::new());
    for c in FIELD.captures_iter(html) {
        let v = c[2].trim();
        match &c[1] {
            "Size" => {
                if let Some((w, h)) = v.split_once('x') {
                    width = w.trim().parse().ok();
                    height = h.trim().parse().ok();
                }
            }
            "Source" if !v.is_empty() => sources.push(unescape(v)),
            "Rating" => tags.extend(b.rating(&v.to_lowercase())),
            _ => {}
        }
    }
    // Thumbnails: thumbs.booru.org/{name}/thumbnails//{dir}/thumbnail_{sha1}.jpg
    let preview_url = file_url.rsplit_once('/').map(|(head, file)| {
        let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
        let head = head.replacen("://img.booru.org/", "://thumbs.booru.org/", 1).replacen("//images/", "/thumbnails//", 1);
        format!("{head}/thumbnail_{stem}.jpg")
    });
    Some(BooruPost {
        page_file: false,
        booru: b,
        url: b.post_url(id),
        id: id.to_string(),
        md5: None,
        tags: ordered(tags),
        sources,
        file_url: Some(file_url),
        width,
        height,
        via_hydrus: false,
        preview_url,
        sample_url: None,
        hidden: None,
        created: None,
        file_type: None,
    })
}

/// rule34.xyz's files: `{cdn}/posts/{id/1000}/{id}/{id}.{format}`. A post
/// lists the formats it has ("100" the MP4, "10" the picture) and whether
/// each is on the CDN.
const R34XYZ_PAGE: i64 = 60;
const R34US_PAGE: usize = 42;
const R34XYZ_CDN: &str = "https://rule34xyz.b-cdn.net";

fn r34xyz_file(b: Booru, p: &Value) -> Option<String> {
    let id = int(p, "id")?;
    let files = p.get("files")?.as_object()?;
    let (fmt, name) = [("100", "mov.mp4"), ("101", "mov720.mp4"), ("102", "mov480.mp4"), ("10", "pic.jpg")]
        .into_iter()
        .find(|(f, _)| files.contains_key(*f))?;
    let on_cdn = files[fmt].as_array().and_then(|a| a.first()).is_some_and(|x| x.as_i64().unwrap_or(0) != 0);
    let root = if on_cdn { R34XYZ_CDN.to_string() } else { format!("https://{}", b.host()) };
    Some(format!("{root}/posts/{}/{id}/{id}.{name}", id / 1000))
}

/// Apply provider-specific numeric tag categories, preserving the first occurrence.
fn numbered_tags(p: &Value, map: &NsMap, name: impl Fn(&Value) -> Option<String>) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for t in p.get("tags").and_then(Value::as_array).into_iter().flatten() {
        let Some(name) = name(t) else { continue };
        let kind = int(t, "type").map(|k| k.to_string());
        if let Some(t) = tag_of(map, kind.as_deref(), &name) {
            if !t.is_empty() && !tags.contains(&t) {
                tags.push(t);
            }
        }
    }
    tags
}

/// A rule34.xyz post (a search item, or `/api/v2/post/{id}` with its tags).
fn parse_r34xyz(b: Booru, p: &Value) -> Option<BooruPost> {
    let id = int(p, "id")?;
    let tags = numbered_tags(p, &b.fam().type_numbers, |t| text(t, "value"));
    let sources = p
        .pointer("/data/sources")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let thumb = format!("{R34XYZ_CDN}/posts/{}/{id}/{id}.pic256.jpg", id / 1000);
    Some(BooruPost {
        page_file: false,
        booru: b,
        url: b.post_url(&id.to_string()),
        id: id.to_string(),
        md5: None,
        tags: ordered(tags),
        sources,
        file_url: r34xyz_file(b, p),
        width: int(p, "width"),
        height: int(p, "height"),
        via_hydrus: false,
        preview_url: Some(thumb.clone()),
        sample_url: Some(thumb),
        hidden: None,
        created: None,
        file_type: None,
    })
}

/// A Sankaku post: `{id, md5, file_url, preview_url, sample_url, rating,
/// status, source, tags: [{tagName, name, type}], created_at: {s}}`.
pub(crate) fn parse_sankaku(b: Booru, p: &Value) -> Option<BooruPost> {
    let id = id_of(p)?;
    let mut tags = numbered_tags(p, &b.fam().type_numbers, |t| text(t, "tagName").or_else(|| text(t, "name")));
    if let Some(r) = text(p, "rating").and_then(|r| b.rating(&r)) {
        tags.push(r);
    }
    let file_url = text(p, "file_url");
    let active = text(p, "status").as_deref().unwrap_or("active") == "active";
    // Idol Complex's lists (December 2026) leave the file out altogether:
    // it's asked for one post at a time (/posts/{id}/fu), when wanted.
    let fetched_apart = p.get("file_url").is_none() && active;
    let hidden = match file_url {
        Some(_) => None,
        None if fetched_apart => None,
        // Guests don't get the files of posts flagged contentious_content.
        None if active => Some("level".to_string()),
        None => Some("deleted".to_string()),
    };
    let file_type = fetched_apart.then(|| text(p, "file_type")).flatten();
    Some(BooruPost {
        page_file: false,
        booru: b,
        url: b.post_url(&id),
        id,
        md5: text(p, "md5").map(|m| m.to_ascii_lowercase()),
        tags: ordered(tags),
        sources: sources_of(text(p, "source").filter(|s| s != "removed")),
        file_url,
        width: int(p, "width"),
        height: int(p, "height"),
        via_hydrus: false,
        preview_url: text(p, "preview_url"),
        sample_url: text(p, "sample_url"),
        hidden,
        created: p.pointer("/created_at/s").and_then(Value::as_i64),
        file_type,
    })
}

/// Scan only the explicitly requested listing page. The legacy web route
/// needs no API credentials, and the scan never fetches media or a file URL.
pub(crate) async fn complex_scan_page(
    http: &crate::http::Http, b: Booru, acct: &BooruAccount, tag: &str,
    page: i64, limit: Option<i64>, legacy: bool,
) -> Result<Value> {
    let mut query = vec![("page", page.to_string()), ("tags", tag.to_string())];
    if let Some(limit) = limit { query.push(("limit", limit.to_string())); }
    if !legacy {
        query.push(("lang", "en".into()));
        return get(http, b, acct, &format!("{}/v2/posts", b.api_base()), &query).await;
    }
    let _foreground = ForegroundRequest::start(b);
    turn(b).await;
    // Match the user's verified /en/posts.json route, without the modern API
    // language parameter or account bearer token on a different host.
    let client = http.builder()?.redirect(reqwest::redirect::Policy::none()).build()?;
    let mut req = client.get("https://chan.sankakucomplex.com/en/posts.json").query(&query)
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(Duration::from_secs(30));
    // Reuse only the user's existing, explicitly verified site session.
    if let Some((cookies, ua)) = crate::booru_check::legacy_session() {
        req = req.header(reqwest::header::COOKIE, cookies).header(reqwest::header::USER_AGENT, ua);
    } else {
        req = req.header(reqwest::header::USER_AGENT, user_agent(b, &BooruAccount::default()));
    }
    // A legacy-site refusal must not invalidate the separate modern API token.
    match send_with_policy(http, b, req, true).await? {
        Value::String(body) if body.trim_start().starts_with('<') => {
            crate::booru_check::forget_legacy();
            Err(Error::other(format!(
                "{} returned a web page instead of the legacy JSON listing. If the site asks for verification, use Open browser check; otherwise the legacy route may be unavailable.", b.host()
            )))
        },
        value => Ok(value),
    }
}

fn complex_keyset_data(value: &Value) -> Result<(&[Value], Option<String>)> {
    let data = value.get("data").and_then(Value::as_array)
        .ok_or_else(|| Error::other("The site did not return a JSON keyset post list."))?;
    let meta = value.get("meta").and_then(Value::as_object)
        .ok_or_else(|| Error::other("The site did not return pagination metadata."))?;
    let next = match meta.get("next") {
        Some(Value::String(next)) if !next.is_empty() => Some(next.clone()),
        Some(Value::String(_)) | Some(Value::Null) | None => None,
        _ => return Err(Error::other("The site returned an invalid continuation cursor.")),
    };
    if data.is_empty() && next.is_some() {
        return Err(Error::other("The site returned an empty page with a continuation cursor."));
    }
    Ok((data, next))
}

async fn complex_keyset_response(
    http: &crate::http::Http, b: Booru, acct: &BooruAccount, search: &str, cursor: Option<&str>,
) -> Result<Value> {
    let mut q = vec![("lang", "en".to_string()), ("limit", PAGE.to_string()), ("tags", search.trim().to_string())];
    if let Some(c) = cursor { q.push(("next", c.to_string())); }
    get(http, b, acct, &format!("{}/v2/posts/keyset", b.api_base()), &q).await
}

/// Same continuation endpoint as Browse; scans additionally require valid pagination.
pub(crate) async fn complex_keyset_page(
    http: &crate::http::Http, b: Booru, acct: &BooruAccount, search: &str, cursor: Option<&str>,
) -> Result<(Vec<Value>, Option<String>)> {
    let v = complex_keyset_response(http, b, acct, search, cursor).await?;
    let (rows, next) = complex_keyset_data(&v)?;
    if next.as_deref().is_some_and(|n| Some(n) == cursor) {
        return Err(Error::other("The site repeated its continuation cursor."));
    }
    Ok((rows.to_vec(), next))
}

/// Sankaku: one post by its id or MD5 (`/v2/posts?tags=id_range:ID`).
async fn sankaku_one(http: &crate::http::Http, b: Booru, acct: &BooruAccount, tag: String) -> Result<Option<BooruPost>> {
    let q = [("lang", "en".to_string()), ("page", "1".to_string()), ("limit", "1".to_string()), ("tags", tag)];
    let v = get(http, b, acct, &format!("{}/v2/posts", b.api_base()), &q).await?;
    let Some(mut post) = v.as_array().and_then(|a| a.first()).and_then(|p| parse_sankaku(b, p)) else { return Ok(None) };
    if post.file_url.is_none() && post.hidden.is_none() {
        // The file, asked for apart (Idol Complex): {data: {file_url, sample_url}}.
        let v = get(http, b, acct, &format!("{}/posts/{}/fu", b.api_base(), post.id), &[("lang", "en".to_string())]).await?;
        let d = v.get("data").unwrap_or(&v);
        post.file_url = text(d, "file_url").or_else(|| text(d, "fallback_url"));
        if post.sample_url.is_none() {
            post.sample_url = text(d, "sample_url");
        }
        if post.file_url.is_none() {
            post.hidden = Some("level".to_string());
        }
    }
    Ok(Some(post))
}

/// Sankaku: a tag, as the first post of its search lists it (with its kind
/// and post count). Its tag search matches loosely and leaves exact names out.
async fn sankaku_tag(http: &crate::http::Http, b: Booru, acct: &BooruAccount, name: &str) -> Result<Option<Value>> {
    let want = name.trim().to_lowercase();
    let q = [("lang", "en".to_string()), ("limit", "1".to_string()), ("tags", want.clone())];
    let v = get(http, b, acct, &format!("{}/v2/posts/keyset", b.api_base()), &q).await?;
    let first = v.pointer("/data/0/tags").and_then(Value::as_array);
    Ok(first.into_iter().flatten().find(|t| text(t, "tagName").is_some_and(|n| n.to_lowercase() == want)).cloned())
}

/// A post with its file and tags, from its own page, for the boorus whose
/// lists leave them out (rule34.us: the file's type; rule34.xyz: the tags;
/// Sankaku: file links that haven't expired).
/// Asked when the file is downloaded.
pub async fn full_post(http: &crate::http::Http, b: Booru, acct: &BooruAccount, id: &str) -> Result<Option<BooruPost>> {
    let base = b.api_base();
    Ok(match b.family() {
        Family::Rule34us => {
            let v = get(http, b, &BooruAccount::default(), &format!("{base}/index.php?r=posts/view&id={id}"), &[]).await?;
            v.as_str().and_then(|h| parse_r34us_view(b, id, h))
        }
        Family::Rule34xyz => {
            let v = get(http, b, &BooruAccount::default(), &format!("{base}/api/v2/post/{id}"), &[]).await?;
            parse_r34xyz(b, &v)
        }
        // Again for fresh file links (they expire), signed in when there's
        // a login (guests get no file for some posts).
        Family::Sankaku => sankaku_one(http, b, acct, format!("id_range:{id}")).await?,
        Family::Gelbooru01 => {
            let v = get(http, b, acct, &format!("{base}/index.php?page=post&s=view&id={id}"), &[]).await?;
            v.as_str().and_then(|h| parse_g01_view(b, id, h))
        }
        _ => None,
    })
}

/// The thumbnail of a post whose list left its file out (`page_file`):
/// the smaller copy its page shows. One request, without the account's
/// API key (Danbooru answers a key on its pages with 401), and asked once
/// per post while the app runs.
pub async fn page_thumb(http: &crate::http::Http, b: Booru, id: &str) -> Result<Option<String>> {
    static SEEN: Lazy<parking_lot::Mutex<HashMap<(Booru, String), Option<String>>>> = Lazy::new(Default::default);
    if b.family() != Family::Danbooru {
        return Ok(None);
    }
    if let Some(t) = SEEN.lock().get(&(b, id.to_string())) {
        return Ok(t.clone());
    }
    let page = get(http, b, &BooruAccount::default(), &format!("{}/posts/{id}", b.api_base()), &[]).await?;
    let thumb = page.as_str().and_then(|h| parse_danbooru_page(h).2);
    SEEN.lock().insert((b, id.to_string()), thumb.clone());
    Ok(thumb)
}

/// Whether a booru's file downloads look the post up first.
/// The banner picture Sankaku (and Idol Complex) send in place of a file
/// when asked too often (a 392×150 PNG, whatever the file's name).
pub const SANKAKU_BANNER_MD5: &str = "859d3e200834652cd87183bf8c1cba99";
pub const SANKAKU_BANNER_SHA256: &str = "f342845116cba1bf1f182e2b61e7ef86ca53cfe16f28a5c66da6243262ec5d06";
pub const SANKAKU_BANNER_SIZE: i64 = 12922;

pub fn is_sankaku_banner(md5: &str) -> bool {
    md5.eq_ignore_ascii_case(SANKAKU_BANNER_MD5)
}

pub fn fetch_before_download(b: Booru) -> bool {
    matches!(b.family(), Family::Rule34us | Family::Rule34xyz | Family::Sankaku | Family::Gelbooru01)
}


/// Log in once with the user name and password and return what is kept in
/// place of the password: Shimmie2's session cookies, Sankaku's token.
pub async fn booru_login(http: &crate::http::Http, b: Booru, user: &str, pass: &str) -> Result<String> {
    match b.family() {
        Family::Sankaku => sankaku_login(http, b, user, pass).await,
        _ => shimmie_login(http, b, user, pass).await,
    }
}

/// Sankaku: `POST /auth/token {login, password}` → a bearer token.
async fn sankaku_login(http: &crate::http::Http, b: Booru, user: &str, pass: &str) -> Result<String> {
    turn(b).await;
    let req = http
        .client()
        .post(format!("{}/auth/token", b.api_base()))
        .header(reqwest::header::USER_AGENT, crate::filehosts::BROWSER_UA)
        .header(reqwest::header::ACCEPT, SANKAKU_ACCEPT)
        .header(reqwest::header::ORIGIN, format!("https://{}", b.host()))
        .json(&serde_json::json!({ "login": user, "password": pass }))
        .timeout(Duration::from_secs(30));
    let r = http.send(req).await?;
    crate::logins::check_temporary_response(b.host(), r.status().as_u16())?;
    let v: Value = r.json().await?;
    match text(&v, "access_token") {
        Some(t) if v.get("success").and_then(Value::as_bool).unwrap_or(true) => Ok(t),
        _ => Err(Error::other(format!(
            "{} didn't log in: {}",
            b.host(),
            text(&v, "error").unwrap_or_else(|| "check the user name and password".into())
        ))),
    }
}

/// Sankaku: whether the token still logs in (`/users/me`).
async fn sankaku_account(http: &crate::http::Http, b: Booru, acct: &BooruAccount) -> Result<BooruAccountInfo> {
    let v = get(http, b, acct, &format!("{}/users/me", b.api_base()), &[("lang", "en".to_string())])
        .await
        .map_err(|_| {
            crate::logins::lost(crate::logins::BOORU, b.key());
            Error::other("not logged in any more: log in again")
        })?;
    let u = v.get("user").unwrap_or(&v);
    Ok(BooruAccountInfo {
        name: text(u, "name").unwrap_or_else(|| acct.user.clone()),
        level: int(u, "level").unwrap_or(0),
        level_name: String::new(),
        tag_limit: None,
        timeout_ms: None,
    })
}

/// Sankaku's API wants this, or it answers with its web page.
const SANKAKU_ACCEPT: &str = "application/vnd.sankaku.api+json;v=2";

/// Shimmie2: log in once with the user name and password and return the
/// session cookies ("shm_user=…; shm_session=…"). The password is kept only
/// when remembered (logins.rs).
/// The session is tied to the address the login came from, so a new address
/// can need a new login.
async fn shimmie_login(http: &crate::http::Http, b: Booru, user: &str, pass: &str) -> Result<String> {
    if b.family() != Family::Shimmie {
        return Err(Error::other(format!("{} has no login", b.host())));
    }
    turn(b).await;
    let client = http.builder()?.redirect(reqwest::redirect::Policy::none()).build()?;
    let req = client
        .post(format!("https://{}/user_admin/login", b.host()))
        .header(reqwest::header::USER_AGENT, user_agent(b, &BooruAccount::default()))
        .form(&[("user", user), ("pass", pass), ("gobu", "Log In")]);
    let r = http.send(req).await?;
    crate::logins::check_temporary_response(b.host(), r.status().as_u16())?;
    let mut user_c = None;
    let mut session_c = None;
    for v in r.headers().get_all(reqwest::header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()) {
        let kv = v.split(';').next().unwrap_or_default().trim();
        let Some((k, val)) = kv.split_once('=') else { continue };
        if val.is_empty() || val == "deleted" {
            continue;
        }
        if k.ends_with("_user") {
            user_c = Some(kv.to_string());
        } else if k.ends_with("_session") {
            session_c = Some(kv.to_string());
        }
    }
    match (user_c, session_c) {
        (Some(u), Some(s)) => Ok(format!("{u}; {s}")),
        _ => Err(Error::other(format!("{} didn't log in: check the user name and password", b.host()))),
    }
}

/// Shimmie2: whether the session cookies still log in (the page has a log-out link).
async fn shimmie_account(http: &crate::http::Http, b: Booru, acct: &BooruAccount) -> Result<BooruAccountInfo> {
    let v = get(http, b, acct, &format!("https://{}/post/list/1", b.host()), &[]).await?;
    let page = v.as_str().unwrap_or_default();
    if !page.contains("user_admin/logout") {
        crate::logins::lost(crate::logins::BOORU, b.key());
        return Err(Error::other("not logged in any more: log in again"));
    }
    Ok(BooruAccountInfo { name: acct.user.clone(), level: 0, level_name: String::new(), tag_limit: None, timeout_ms: None })
}

fn user_agent(b: Booru, acct: &BooruAccount) -> String {
    let v = env!("CARGO_PKG_VERSION");
    if b.family() == Family::E621 && !acct.user.is_empty() {
        format!("StashDDL/{v} (by {} on e621)", acct.user)
    } else {
        format!("StashDDL/{v} (https://github.com/CuddleBear92/StashDDL)")
    }
}

/// A Cookie header without the site's login session (`_danbooru2_session`
/// and the like).
fn without_session_cookie(cookies: &str) -> String {
    cookies
        .split("; ")
        .filter(|c| !c.split('=').next().unwrap_or("").ends_with("_session"))
        .collect::<Vec<_>>()
        .join("; ")
}

async fn get(http: &crate::http::Http, b: Booru, acct: &BooruAccount, url: &str, query: &[(&str, String)]) -> Result<Value> {
    let _foreground = ForegroundRequest::start(b);
    turn(b).await;
    send(http, b, get_request(http, b, acct, url, query)).await
}

fn get_request(http: &crate::http::Http, b: Booru, acct: &BooruAccount, url: &str, query: &[(&str, String)]) -> reqwest::RequestBuilder {
    let mut q: Vec<(&str, String)> = query.to_vec();
    let mut req = http.client().get(url);
    if acct.enabled && !acct.user.is_empty() && !acct.api_key.is_empty() {
        match b.family() {
            Family::Danbooru => {
                q.push(("login", acct.user.clone()));
                q.push(("api_key", acct.api_key.clone()));
            }
            Family::Gelbooru => {
                q.push(("user_id", acct.user.clone()));
                q.push(("api_key", acct.api_key.clone()));
            }
            Family::E621 => req = req.basic_auth(&acct.user, Some(&acct.api_key)),
            // The session cookies from `shimmie_login`.
            Family::Shimmie if b.key() == "paheal" => req = req.header(reqwest::header::COOKIE, format!("ui-tnc-agreed=true; {}", acct.api_key)),
            Family::Shimmie => req = req.header(reqwest::header::COOKIE, &acct.api_key),
            // The token from `sankaku_login`.
            Family::Sankaku => req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {}", acct.api_key)),
            Family::Moebooru | Family::Rule34us | Family::Rule34xyz | Family::Gelbooru01 => {}
        }
    }
    // paheal shows its terms page until they're agreed to.
    if b.key() == "paheal" && !(acct.enabled && !acct.user.is_empty() && !acct.api_key.is_empty()) {
        req = req.header(reqwest::header::COOKIE, "ui-tnc-agreed=true");
    }
    if b.family() == Family::Sankaku {
        req = req.header(reqwest::header::ORIGIN, format!("https://{}", b.host()));
    }
    // Passed its browser check in a window: that window's cookies and
    // User-Agent (the check's clearance is tied to both).
    let mut ua = user_agent(b, acct);
    if let Some((cookies, window_ua)) = crate::booru_check::session(b) {
        let own = (b.family() == Family::Shimmie && acct.enabled && !acct.api_key.is_empty()).then(|| acct.api_key.clone());
        // Danbooru refuses an API key next to a login cookie (401 "can't
        // include both"): with the key, the window's session cookie stays
        // home (the check's own cookies still go).
        let keyed = b.family() == Family::Danbooru && q.iter().any(|(k, _)| *k == "api_key");
        let cookies = if keyed { without_session_cookie(&cookies) } else { cookies };
        req = req.header(
            reqwest::header::COOKIE,
            own.map_or(cookies.clone(), |o| format!("{o}; {cookies}")),
        );
        ua = window_ua;
    }
    req.query(&q)
        .header(reqwest::header::USER_AGENT, ua)
        .header(
            reqwest::header::ACCEPT,
            if b.family() == Family::Sankaku {
                SANKAKU_ACCEPT
            } else if url.contains(".json") || url.ends_with("index.php") {
                "application/json"
            } else if url.contains(".xml") {
                "application/xml, text/xml"
            } else {
                "text/html"
            },
        )
        .timeout(Duration::from_secs(30))
}

/// rule34.xyz's API: a JSON body POSTed.
async fn post_json(http: &crate::http::Http, b: Booru, url: &str, body: &Value) -> Result<Value> {
    let _foreground = ForegroundRequest::start(b);
    turn(b).await;
    let req = http
        .client()
        .post(url)
        .json(body)
        .header(reqwest::header::USER_AGENT, crate::filehosts::BROWSER_UA)
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(Duration::from_secs(30));
    send(http, b, req).await
}

/// A bot check page (Cloudflare's "Just a moment…", or a site's own
/// verification page) in place of the API's answer.
pub(crate) fn bot_check(body: &str) -> bool {
    let head: String = body.chars().take(2000).collect();
    head.trim_start().starts_with('<')
        && (head.contains("<title>Just a moment...</title>") || head.contains("challenge-platform") || head.contains("| Verification</title>"))
}

/// Send a request to a booru and read its answer: JSON, or a page's HTML
/// as a string.
async fn send(http: &crate::http::Http, b: Booru, req: reqwest::RequestBuilder) -> Result<Value> {
    send_with_policy(http, b, req, false).await
}

async fn send_with_policy(http: &crate::http::Http, b: Booru, req: reqwest::RequestBuilder, legacy: bool) -> Result<Value> {
    let res = http.send(req).await.map_err(|e| match e {
        Error::Http(e) => Error::Unreachable(format!("{}: {e}", b.host())),
        other => other,
    })?;
    let status = res.status().as_u16();
    if legacy {
        crate::booru_check::update_legacy_cookies(res.headers());
    } else {
        crate::booru_check::update_cookies(b, res.headers());
    }
    let body = res.text().await?;
    crate::activity::received(body.len());
    if bot_check(&body) {
        let had = if legacy {
            let had = crate::booru_check::legacy_session().is_some();
            crate::booru_check::forget_legacy();
            had
        } else {
            let had = crate::booru_check::session(b).is_some();
            crate::booru_check::forget(b);
            had
        };
        // Passed before: the window opens again for the user to pass it.
        if had && !legacy && VERIFYING.try_with(|_| ()).is_err() {
            crate::booru_check::reopen(b);
        }
        let msg = if legacy {
            format!("{} answered with a browser check instead of its legacy JSON listing. Use Open browser check to sign in and verify the listing.", b.host())
        } else { format!(
            "{} answered with a browser check (bot protection) instead of its API{}: pass it with Open browser check, try again later, or turn it off in Settings → Boorus",
            b.host(),
            if had { ", again" } else { "" }
        ) };
        rest(b, Duration::from_secs(60 * 60), &msg);
        return Err(Error::other(msg));
    }
    match status {
        200..=299 => {}
        // Shimmie2 answers a search that finds nothing with "404".
        404 if matches!(b.family(), Family::Shimmie | Family::Rule34xyz) => return Ok(Value::Null),
        429 | 503 => {
            let msg = format!("{} is rate limiting ({status}): resting 10 minutes", b.host());
            rest(b, Duration::from_secs(10 * 60), &msg);
            return Err(Error::other(msg));
        }
        301 | 302 | 303 | 307 | 308 | 401 | 403 if legacy => {
            crate::booru_check::forget_legacy();
            let msg = format!("{} refused the legacy listing ({status}). If the site asks for verification, use Open browser check; otherwise try again later.", b.host());
            rest(b, Duration::from_secs(60 * 60), &msg);
            return Err(Error::other(msg));
        }
        401 | 403 => {
            // A password login whose session or token ran out: renewed
            // with the saved password.
            if matches!(b.family(), Family::Shimmie | Family::Sankaku) {
                crate::logins::lost(crate::logins::BOORU, b.key());
            }
            // Server error bodies can echo the URL, including credentials.
            let msg = format!(
                "{} refused the request ({status}): check the account in Settings → Accounts",
                b.host()
            );
            rest(b, Duration::from_secs(60 * 60), &msg);
            // Behind a browser check: the refusal may be the check's
            // clearance running out; its window opens again.
            if crate::booru_check::behind_check(b) {
                crate::booru_check::reopen(b);
            }
            return Err(Error::Unauthorized(msg));
        }
        _ => {
            return Err(Error::other(format!(
                "{} answered with HTTP {status}",
                b.host()
            )))
        }
    }
    let body = body.trim();
    if body.is_empty() {
        return Ok(Value::Null);
    }
    // Gelbooru-type boorus answer with XML when they don't do JSON.
    if body.starts_with('<') {
        return Ok(Value::String(body.to_string()));
    }
    serde_json::from_str(body).map_err(|_| Error::other(format!("{} didn't answer with JSON", b.host())))
}

/// The tags' kinds from a post page's tag list (`<li class="tag-type-artist">
/// … <a href="…tags=name">`), the way gallery-dl reads them.
fn html_tag_kinds(html: &str) -> Kinds {
    static LI: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r#"class="tag-type-([^"' ]+)[^"]*"[\s\S]*?[?&;]tags=([^"'&+]+)""#).unwrap());
    let mut out = HashMap::new();
    for c in LI.captures_iter(html) {
        let name = urlencoding::decode(&c[2]).map(|n| n.into_owned()).unwrap_or_else(|_| c[2].to_string());
        out.insert(name.replace("&amp;", "&").replace("&#039;", "'").replace("&quot;", "\""), c[1].to_string());
    }
    out
}

async fn page_tag_kinds(http: &crate::http::Http, b: Booru, acct: &BooruAccount, url: &str) -> Result<Kinds> {
    match get(http, b, acct, url, &[]).await {
        Ok(Value::String(html)) => Ok(html_tag_kinds(&html)),
        Err(Error::NetworkPaused) => Err(Error::NetworkPaused),
        _ => Ok(HashMap::new()),
    }
}

/// `<tag type="1" name="x" …/>` from a Gelbooru tag API's XML answer.
fn xml_tag_kinds(xml: &str) -> Kinds {
    static TAG: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r"<tag\s[^>]*>").unwrap());
    static ATTR: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"(\w+)="([^"]*)""#).unwrap());
    let mut out = HashMap::new();
    for t in TAG.find_iter(xml) {
        let (mut name, mut kind) = (None, None);
        for c in ATTR.captures_iter(t.as_str()) {
            match &c[1] {
                "name" => name = Some(unescape(&c[2])),
                "type" => kind = Some(c[2].to_string()),
                _ => {}
            }
        }
        if let (Some(n), Some(k)) = (name, kind) {
            out.insert(n, k);
        }
    }
    out
}

/// The booru's post with this MD5, if it has one.
pub async fn lookup_md5(http: &crate::http::Http, b: Booru, acct: &BooruAccount, md5: &str) -> Result<Option<BooruPost>> {
    let md5 = md5.to_ascii_lowercase();
    let base = b.api_base();
    let by_md5 = || vec![("tags", format!("md5:{md5}")), ("limit", "1".to_string())];
    Ok(match b.family() {
        Family::Danbooru => {
            let v = get(http, b, acct, &format!("{base}/posts.json"), &by_md5()).await?;
            parse_danbooru(b, &v)
        }
        Family::E621 => {
            let mut q = by_md5();
            q.push(("mode", "extended".into()));
            let v = get(http, b, acct, &format!("{base}/posts.json"), &q).await?;
            let Some(found) = parse_e621(b, &v, &HashMap::new()) else {
                return Ok(None);
            };
            // Flat tags (no `mode=extended`): their kinds come from the tag API.
            let p = v.get("posts").unwrap_or(&v).as_array().and_then(|a| a.first()).cloned().unwrap_or(Value::Null);
            let Some(flat) = p.get("tags").and_then(Value::as_array) else {
                return Ok(Some(found));
            };
            let flat: Vec<String> = flat.iter().filter_map(Value::as_str).map(str::to_string).collect();
            let mut kinds = HashMap::new();
            for chunk in flat.chunks(100) {
                let q = [("search[name]", chunk.join(",")), ("limit", "320".to_string())];
                let t = match get(http, b, acct, &format!("{base}/tags.json"), &q).await {
                    Ok(tags) => tags,
                    Err(Error::NetworkPaused) => return Err(Error::NetworkPaused),
                    Err(_) => break,
                };
                for x in t.as_array().into_iter().flatten() {
                    if let (Some(n), Some(k)) = (text(x, "name"), int(x, "category")) {
                        kinds.insert(n, k.to_string());
                    }
                }
            }
            if kinds.is_empty() {
                Some(found)
            } else {
                parse_e621(b, &v, &kinds)
            }
        }
        Family::Shimmie => {
            // One match goes to its post page; several stay a list.
            let v = get(http, b, acct, &format!("{base}/post/list/md5={md5}/1"), &[]).await?;
            let Some(html) = v.as_str() else { return Ok(None) };
            match parse_shimmie_view(b, html) {
                Some(p) => Some(p),
                None => match parse_shimmie_list(b, html).into_iter().find(|p| p.md5.as_deref() == Some(md5.as_str())) {
                    Some(p) => {
                        let v = get(http, b, acct, &p.url, &[]).await?;
                        v.as_str().and_then(|h| parse_shimmie_view(b, h)).or(Some(p))
                    }
                    None => None,
                },
            }
            .filter(|p| p.md5.as_deref() == Some(md5.as_str()))
        }
        Family::Rule34us => {
            let v = get(http, b, acct, &format!("{base}/index.php?r=posts/index&q=md5:{md5}"), &[]).await?;
            let Some(found) = v.as_str().and_then(|h| parse_r34us_list(b, h).into_iter().find(|p| p.md5.as_deref() == Some(md5.as_str()))) else {
                return Ok(None);
            };
            // The post page has the file and the tags' kinds.
            match full_post(http, b, acct, &found.id).await {
                Ok(post) => post.or(Some(found)),
                Err(Error::NetworkPaused) => return Err(Error::NetworkPaused),
                Err(_) => Some(found),
            }
        }
        // rule34.xyz gives no hashes (and re-encodes its files); booru.org
        // names its files by SHA-1 and has no md5: search.
        Family::Rule34xyz | Family::Gelbooru01 => None,
        Family::Sankaku => sankaku_one(http, b, acct, format!("md5:{md5}")).await?,
        Family::Moebooru => {
            let v = get(http, b, acct, &format!("{base}/post.json"), &by_md5()).await?;
            let Some(found) = parse_moebooru(b, &v, &HashMap::new()) else {
                return Ok(None);
            };
            // The API leaves out the tags' kinds; the post page has them.
            let kinds = page_tag_kinds(http, b, acct, &found.url).await?;
            if kinds.is_empty() {
                Some(found)
            } else {
                parse_moebooru(b, &v, &kinds)
            }
        }
        Family::Gelbooru => {
            let dapi = |s: &str| {
                vec![
                    ("page", "dapi".to_string()),
                    ("s", s.to_string()),
                    ("q", "index".to_string()),
                    ("json", "1".to_string()),
                ]
            };
            let mut q = dapi("post");
            q.extend(by_md5());
            let v = get(http, b, acct, &format!("{base}/index.php"), &q).await?;
            let fam = b.fam();
            let Some(found) = parse_gelbooru(b, &v, &HashMap::new(), &fam.tag_types) else {
                return Ok(None);
            };
            // The tags' kinds (artist, character, …) come from the tag API.
            let names: Vec<String> = words(
                v.get("post").unwrap_or(&v).as_array().and_then(|a| a.first()).unwrap_or(&Value::Null),
                "tags",
            )
            .map(str::to_string)
            .collect();
            if names.is_empty() {
                return Ok(Some(found));
            }
            let mut kinds = HashMap::new();
            let mut q = dapi("tag");
            q.push(("names", names.join(" ")));
            q.push(("limit", names.len().to_string()));
            if let Ok(t) = get(http, b, acct, &format!("{base}/index.php"), &q).await {
                for x in t.get("tag").and_then(Value::as_array).into_iter().flatten() {
                    if let (Some(n), Some(k)) = (text(x, "name"), int(x, "type")) {
                        kinds.insert(n, k.to_string());
                    }
                }
                // Some (safebooru.org) answer the tag API in XML only.
                if let Some(xml) = t.as_str() {
                    kinds.extend(xml_tag_kinds(xml));
                }
            }
            if names.iter().any(|n| kinds.contains_key(n)) {
                parse_gelbooru(b, &v, &kinds, &fam.tag_types)
            } else {
                // safebooru.org ignores the names asked for: read the post page.
                let kinds = page_tag_kinds(http, b, acct, &found.url).await?;
                if kinds.is_empty() {
                    Some(found)
                } else {
                    parse_gelbooru(b, &v, &kinds, &fam.page_tag_types)
                }
            }
        }
    })
}

// ---- Creators on the boorus ----------------------------------------------

/// A creator on a booru: the search for their posts (their artist tag, or
/// what was set by hand) and how many posts it finds.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatorBooru {
    pub booru: Booru,
    pub search: Option<String>,
    /// "user": set by hand; "files": the artist tag of the creator's files
    /// found there; "other": that tag, found on another booru; "name": the
    /// creator's name is an artist there; "none": not found; "unchecked".
    pub source: String,
    pub count: Option<i64>,
    /// The booru's search page.
    pub url: Option<String>,
    pub checked_at: i64,
    /// How much of the search is downloaded (from the posts listed so far).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<BooruProgress>,
}

/// How much of a creator's booru search is downloaded.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BooruProgress {
    /// Listed posts whose file is on disk (by MD5 or SHA-256).
    pub have: i64,
    /// Listed posts that can be downloaded: with a file (not taken down,
    /// deleted or above the account's level) and not blacklisted.
    pub downloadable: i64,
    /// Every post of the search has been listed (else the counts are of the
    /// posts seen so far, and `count` is the better total).
    pub indexed: bool,
}

/// A page of a booru's search.
/// What a Danbooru account's level allows (from /profile.json).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BooruAccountInfo {
    pub name: String,
    pub level: i64,
    /// "Member", "Gold", "Platinum", "Builder", ...
    pub level_name: String,
    /// Tags one search may hold (None: no limit).
    pub tag_limit: Option<i64>,
    pub timeout_ms: Option<i64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BooruPage {
    pub items: Vec<BooruListed>,
    /// Where the next page starts (None: the last page).
    pub next: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BooruListed {
    #[serde(flatten)]
    pub post: BooruPost,
    /// A downloaded file is this post's file (same MD5).
    pub downloaded: bool,
    /// That file in the library (shown from disk instead of the booru).
    pub library_id: Option<i64>,
    /// Its file is in the download queue (waiting, running or failed).
    pub queued: bool,
    /// On the blacklist: never downloaded.
    pub blocked: bool,
    /// A site's post has the same file (its title and a way to open it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_post: Option<SitePostRef>,
    /// A blacklisted tag it has (never downloaded).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag_blocked: Option<String>,
    /// Merged listing: the other boorus' posts with the same file (by MD5).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<BooruRef>,
}

/// A booru post, by where it is.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BooruRef {
    pub booru: Booru,
    pub id: String,
    pub url: String,
}

/// Where each booru's next page starts in the merged listing; a booru that
/// isn't in it hasn't been asked yet, `None`: its search has ended.
#[derive(Debug, Default, Serialize, Deserialize)]
struct MergedCursor(BTreeMap<String, Option<String>>);

/// Several boorus' pages as one: taken in turn, one post from each booru at a
/// time, and posts with the same file (by MD5) shown once.
fn merge_pages(pages: Vec<Vec<BooruListed>>) -> Vec<BooruListed> {
    let mut out: Vec<BooruListed> = Vec::new();
    let mut by_md5: HashMap<String, usize> = HashMap::new();
    let mut iters: Vec<_> = pages.into_iter().map(|v| v.into_iter()).collect();
    loop {
        let mut any = false;
        for it in iters.iter_mut() {
            let Some(p) = it.next() else { continue };
            any = true;
            let key = p.post.md5.as_ref().map(|m| m.to_ascii_lowercase());
            match key.as_ref().and_then(|k| by_md5.get(k)) {
                Some(&i) => {
                    let first = &mut out[i];
                    first.also.push(BooruRef { booru: p.post.booru, id: p.post.id.clone(), url: p.post.url.clone() });
                    first.downloaded |= p.downloaded;
                    first.library_id = first.library_id.or(p.library_id);
                    first.queued |= p.queued;
                    first.blocked |= p.blocked;
                    if first.tag_blocked.is_none() {
                        first.tag_blocked = p.tag_blocked;
                    }
                    if first.site_post.is_none() {
                        first.site_post = p.site_post;
                    }
                    if first.post.file_url.is_none() && p.post.file_url.is_some() {
                        // The one to show and download: a post with a file.
                        let other = std::mem::replace(&mut first.post, p.post);
                        let moved = BooruRef { booru: other.booru, id: other.id, url: other.url };
                        let last = first.also.len() - 1;
                        first.also[last] = moved;
                    }
                }
                None => {
                    if let Some(k) = key {
                        by_md5.insert(k, out.len());
                    }
                    out.push(p);
                }
            }
        }
        if !any {
            return out;
        }
    }
}

/// Legacy numbered page size, and the default for unchanged endpoints.
const PAGE: usize = 60;

fn listing_page_size(key: &str) -> usize {
    match key {
        "sakugabooru" | "konachan" | "yandere" => 250,
        "danbooru" | "atfbooru" => 200,
        "e621" => 320,
        "safebooruorg" => 100,
        _ => PAGE,
    }
}

/// Moebooru gives a limit metatag precedence over the URL. Use the
/// client's size on both fresh and resumed numbered pages.
fn listing_tags(key: &str, search: &str) -> String {
    if matches!(key, "sakugabooru" | "konachan" | "yandere") {
        search.split_whitespace().filter(|tag| {
            !tag.split_once(':').is_some_and(|(name, _)| name.eq_ignore_ascii_case("limit"))
        }).collect::<Vec<_>>().join(" ")
    } else {
        search.to_string()
    }
}

/// Numbered pages depend on their size. Keep older walks at the size they
/// started with. The idle cache's ID checkpoints don't carry a page size.
fn numbered_listing_page(key: &str, first: u32, cursor: Option<&str>) -> (u32, usize) {
    let current = listing_page_size(key);
    match cursor {
        None => (first, current),
        Some(c) => {
            if let Some((size, page)) = c.split_once(':') {
                if let (Ok(size), Ok(page)) = (size.parse::<usize>(), page.parse::<u32>()) {
                    if size == current || (size == 100 && key == "sakugabooru") {
                        return (page, size);
                    }
                }
            }
            (c.parse().unwrap_or(first), PAGE)
        }
    }
}

fn next_numbered_listing_page(page: u32, size: usize, received: usize) -> Option<String> {
    // Sites may silently clamp a large limit. Don't mistake a shorter
    // nonempty response for the end; one empty request confirms it.
    if received == 0 || (size <= 100 && received < size) {
        return None;
    }
    let next = page.checked_add(1)?;
    Some(if size == PAGE { next.to_string() } else { format!("{size}:{next}") })
}

fn next_id_listing_page(lowest: i64, previous: Option<&str>) -> Option<String> {
    let before = previous.and_then(|c| c.strip_prefix('b')).and_then(|id| id.parse::<i64>().ok());
    if before.is_some_and(|bound| lowest >= bound) {
        return None;
    }
    Some(format!("b{lowest}"))
}

#[cfg(test)]
#[test]
fn listing_sizes_and_cursors() {
    for (key, size) in [("sakugabooru", 250), ("konachan", 250), ("yandere", 250),
        ("danbooru", 200), ("atfbooru", 200), ("e621", 320), ("safebooruorg", 100),
        ("paheal", 60), ("e926", 60), ("bleachbooru", 60)] {
        assert_eq!(listing_page_size(key), size);
    }
    assert_eq!(listing_tags("konachan", "boats LIMIT:5 id:<900"), "boats id:<900");
    assert_eq!(listing_tags("xbooru", "boats limit:5"), "boats limit:5");
    assert_eq!(numbered_listing_page("sakugabooru", 1, None), (1, 250));
    assert_eq!(numbered_listing_page("sakugabooru", 1, Some("100:2")), (2, 100));
    assert_eq!(numbered_listing_page("sakugabooru", 1, Some("2")), (2, 60));
    assert_eq!(numbered_listing_page("safebooruorg", 0, Some("100:4")), (4, 100));
    assert_eq!(numbered_listing_page("konachan", 1, Some("250:2")), (2, 250));
    assert_eq!(next_numbered_listing_page(1, 250, 100).as_deref(), Some("250:2"));
    assert_eq!(next_numbered_listing_page(2, 250, 0), None);
    assert_eq!(next_numbered_listing_page(2, 100, 99), None);
    assert_eq!(next_numbered_listing_page(2, 60, 60).as_deref(), Some("3"));
    assert_eq!(next_id_listing_page(995, Some("b1000")).as_deref(), Some("b995"));
    assert_eq!(next_id_listing_page(1000, Some("b1000")), None);
}

/// How long a creator's search and post count are kept before asking again.
const CREATOR_RECHECK_SECS: i64 = 90 * 86_400;
/// Artist-kind tags that aren't artists.
const NOT_ARTISTS: &[&str] = &[
    "anonymous", "unknown artist", "artist request", "third-party edit", "conditional dnp", "sound warning", "avoid posting",
    "unknown_artist",
];

static SHIMMIE_LAST: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"href="/post/list/[^"]*?/(\d+)">Last</a>"#).unwrap());
static R34US_LAST: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"[?&;]page=(\d+)"[^>]*alt="last page""#).unwrap());
static G01_LAST: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"[?&;]pid=(\d+)"[^>]*alt="last page""#).unwrap());
/// booru.org's list pages: 20 posts.
const G01_PAGE: usize = 20;

/// A booru.org board's list page for a search ("all" when empty), from a
/// post offset.
fn g01_list_url(b: Booru, search: &str, pid: i64) -> String {
    let tags = if search.trim().is_empty() { "all".to_string() } else { urlencoding::encode(search.trim()).into_owned() };
    format!("{}/index.php?page=post&s=list&tags={tags}&pid={pid}", b.api_base())
}

/// The page number a list's "Last" link goes to.
fn last_page(re: &regex::Regex, html: &str) -> Option<i64> {
    re.captures(html).and_then(|c| c[1].parse().ok())
}

static XML_COUNT: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"<posts\b[^>]*\bcount="(\d+)""#).unwrap());

fn sankaku_post_count(tag: &Value) -> Option<i64> {
    ["total_post_count", "post_count"]
        .into_iter()
        .find_map(|key| int(tag, key).filter(|&n| n >= 0))
}

/// How many posts a search finds (None: the booru doesn't say).
pub(crate) async fn post_count(http: &crate::http::Http, b: Booru, acct: &BooruAccount, search: &str) -> Result<Option<i64>> {
    let base = b.api_base();
    let counted = |v: &Value| {
        v.as_str()
            .and_then(|x| XML_COUNT.captures(x))
            .and_then(|c| c[1].parse().ok())
            .or_else(|| v.pointer("/@attributes/count").and_then(|c| c.as_i64().or_else(|| c.as_str()?.parse().ok())))
    };
    Ok(match b.family() {
        Family::Danbooru => get(http, b, acct, &format!("{base}/counts/posts.json"), &[("tags", search.to_string())])
            .await?
            .pointer("/counts/posts")
            .and_then(Value::as_i64),
        Family::E621 => {
            // e621 counts single tags only (its tag API).
            if search.split_whitespace().count() != 1 {
                return Ok(None);
            }
            let v = get(http, b, acct, &format!("{base}/tags.json"), &[("search[name]", search.trim().to_string())]).await?;
            Some(v.as_array().and_then(|a| a.first()).and_then(|t| int(t, "post_count")).unwrap_or(0))
        }
        Family::Moebooru => {
            let q = [("tags", search.to_string()), ("limit", "1".to_string())];
            counted(&get(http, b, acct, &format!("{base}/post.xml"), &q).await?)
        }
        // No count, but the list links its last page: the pages before it
        // are full, so (last - 1) full pages and the last page's posts.
        Family::Shimmie => {
            let tags = shimmie_tags(search);
            let v = get(http, b, acct, &format!("{base}/post/list/{tags}/1"), &[]).await?;
            let Some(h) = v.as_str() else { return Ok(Some(0)) };
            if parse_shimmie_view(b, h).is_some() {
                // One post: the search goes straight to it.
                Some(1)
            } else {
                let first = parse_shimmie_list(b, h).len() as i64;
                match last_page(&SHIMMIE_LAST, h) {
                    Some(n) if n > 1 => {
                        let v = get(http, b, acct, &format!("{base}/post/list/{tags}/{n}"), &[]).await?;
                        let last = v.as_str().map(|h| parse_shimmie_list(b, h).len() as i64).unwrap_or(0);
                        Some((n - 1) * first + last)
                    }
                    _ => Some(first),
                }
            }
        }
        // The last page's offset, and its posts.
        Family::Gelbooru01 => {
            let v = get(http, b, acct, &g01_list_url(b, search, 0), &[]).await?;
            let h = v.as_str().unwrap_or_default();
            let first = parse_g01_list(b, h).len() as i64;
            match last_page(&G01_LAST, h) {
                Some(pid) if pid > 0 => {
                    let v = get(http, b, acct, &g01_list_url(b, search, pid), &[]).await?;
                    Some(pid + v.as_str().map(|h| parse_g01_list(b, h).len() as i64).unwrap_or(0))
                }
                _ => Some(first),
            }
        }
        // Pages count from 0.
        Family::Rule34us => {
            let url = format!("{base}/index.php?r=posts/index&q={}", urlencoding::encode(search.trim()));
            let v = get(http, b, acct, &url, &[]).await?;
            let h = v.as_str().unwrap_or_default();
            let first = parse_r34us_list(b, h).len() as i64;
            match last_page(&R34US_LAST, h) {
                Some(n) if n > 0 => {
                    let v = get(http, b, acct, &format!("{url}&page={n}"), &[]).await?;
                    let last = v.as_str().map(|h| parse_r34us_list(b, h).len() as i64).unwrap_or(0);
                    Some(n * first + last)
                }
                _ => Some(first),
            }
        }
        // Its API gives no total.
        Family::Rule34xyz => None,
        // Single tags only: the tag's post count.
        Family::Sankaku => {
            if search.split_whitespace().count() != 1 {
                return Ok(None);
            }
            let t = sankaku_tag(http, b, acct, search.trim()).await?;
            t.as_ref().and_then(sankaku_post_count)
        }
        Family::Gelbooru => {
            let q = [
                ("page", "dapi".to_string()),
                ("s", "post".to_string()),
                ("q", "index".to_string()),
                ("limit", "0".to_string()),
                ("tags", search.to_string()),
            ];
            counted(&get(http, b, acct, &format!("{base}/index.php"), &q).await?)
        }
    })
}

/// The booru's artist tag for a name, or for an artist it lists the name as
/// an alias of. (All four APIs number the artist kind 1.)
pub(crate) async fn artist_tag(http: &crate::http::Http, b: Booru, acct: &BooruAccount, name: &str) -> Result<Option<String>> {
    let base = b.api_base();
    Ok(match b.family() {
        Family::Danbooru | Family::E621 => {
            let q = [("search[any_name_matches]", name.to_string()), ("limit", "20".to_string())];
            let v = get(http, b, acct, &format!("{base}/artists.json"), &q).await?;
            let list: Vec<&Value> = v
                .as_array()
                .into_iter()
                .flatten()
                .filter(|a| !a.get("is_deleted").and_then(Value::as_bool).unwrap_or(false))
                .filter(|a| a.get("is_active").and_then(Value::as_bool).unwrap_or(true))
                .collect();
            let exact = list.iter().find(|a| text(a, "name").is_some_and(|n| n.eq_ignore_ascii_case(name)));
            let alias = || {
                list.iter().find(|a| {
                    a.get("other_names")
                        .and_then(Value::as_array)
                        .is_some_and(|o| o.iter().filter_map(Value::as_str).any(|n| n.eq_ignore_ascii_case(name)))
                })
            };
            exact.or_else(alias).and_then(|a| text(a, "name"))
        }
        // No tag kinds on rule34hentai: a tag of that name with posts.
        Family::Shimmie => {
            let v = get(http, b, acct, &format!("{base}/post/list/{}/1", shimmie_tags(name)), &[]).await?;
            v.as_str()
                .filter(|h| parse_shimmie_view(b, h).is_some() || !parse_shimmie_list(b, h).is_empty())
                .map(|_| name.to_string())
        }
        // Lists have no tag kinds: a post found by the name has it as its
        // artist (on its page).
        Family::Rule34us | Family::Rule34xyz => {
            let (posts, _) = search_posts(http, b, acct, name, None).await?;
            let want = tag("creator", name);
            let mut hit = None;
            if let Some(first) = posts.first() {
                if let Some(full) = full_post(http, b, acct, &first.id).await? {
                    hit = full.tags.contains(&want).then(|| name.to_string());
                }
            }
            hit
        }
        // No tag kinds anywhere: a tag of that name with posts.
        Family::Gelbooru01 => {
            let v = get(http, b, acct, &g01_list_url(b, name, 0), &[]).await?;
            v.as_str().filter(|h| !parse_g01_list(b, h).is_empty()).map(|_| name.to_string())
        }
        Family::Sankaku => sankaku_tag(http, b, acct, name)
            .await?
            .filter(|t| int(t, "type") == Some(1) && int(t, "post_count").unwrap_or(0) > 0)
            .and_then(|t| text(&t, "tagName")),
        Family::Moebooru => {
            let q = [("name", name.to_string()), ("limit", "50".to_string())];
            let v = get(http, b, acct, &format!("{base}/tag.json"), &q).await?;
            v.as_array()
                .into_iter()
                .flatten()
                .find(|t| text(t, "name").as_deref() == Some(name) && int(t, "type") == Some(1) && int(t, "count").unwrap_or(0) > 0)
                .map(|_| name.to_string())
        }
        Family::Gelbooru => {
            let q = [
                ("page", "dapi".to_string()),
                ("s", "tag".to_string()),
                ("q", "index".to_string()),
                ("json", "1".to_string()),
                ("name", name.to_string()),
            ];
            let v = get(http, b, acct, &format!("{base}/index.php"), &q).await?;
            let mut kinds: Kinds = HashMap::new();
            for x in v.get("tag").and_then(Value::as_array).into_iter().flatten() {
                if let (Some(n), Some(k)) = (text(x, "name"), int(x, "type")) {
                    kinds.insert(n, k.to_string());
                }
            }
            if let Some(xml) = v.as_str() {
                kinds.extend(xml_tag_kinds(xml));
            }
            (kinds.get(name).map(String::as_str) == Some("1")).then(|| name.to_string())
        }
    })
}

/// Booru tag spellings of a creator's names: `some_name`, `somename`.
fn name_guesses(names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in names {
        let n = n.trim().to_lowercase();
        let under = n.split_whitespace().collect::<Vec<_>>().join("_");
        let bare: String = n.chars().filter(|c| c.is_alphanumeric()).collect();
        for g in [under, bare] {
            if g.chars().count() >= 3 && !out.contains(&g) {
                out.push(g);
            }
        }
    }
    out.truncate(4);
    out
}

/// A page of a booru's search, and where the next one starts.
/// A pasted booru link: the booru, and the search that shows it (the tags
/// of a search page, or `id:<post>` for a post page).
pub fn parse_link(url: &str) -> Option<(Booru, String)> {
    let b = Booru::for_url(url)?;
    let rest = url.trim().split_once("://")?.1;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let query = query.split('#').next().unwrap_or("");
    let segs: Vec<&str> = path.split('#').next().unwrap_or("").split('/').skip(1).filter(|s| !s.is_empty()).collect();
    let decode = |s: &str| {
        urlencoding::decode(&s.replace('+', " ")).map(|x| x.into_owned()).unwrap_or_else(|_| s.to_string())
    };
    let param = |k: &str| query.split('&').find_map(|kv| kv.strip_prefix(k)?.strip_prefix('=')).map(decode);
    // booru.org boards: booru.org/<name>/index.php…
    let segs: Vec<&str> = if b.family() == Family::Gelbooru01 && segs.first().is_some_and(|s| *s != "index.php") && b.host() == "booru.org" {
        segs[1..].to_vec()
    } else if b.family() == Family::Sankaku && segs.first().is_some_and(|s| s.len() == 2) {
        // Sankaku's language prefix: /en/posts/<id>.
        segs[1..].to_vec()
    } else {
        segs
    };
    let seg = |i: usize| segs.get(i).copied().unwrap_or("");
    let id_ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric());
    let post = |id: &str| id_ok(id).then(|| (b, format!("id:{id}")));
    let tags = |t: Option<String>| t.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).map(|t| (b, t));
    match b.family() {
        Family::Gelbooru | Family::Gelbooru01 => match param("s").as_deref() {
            Some("view") => post(&param("id")?),
            Some("list") => tags(param("tags")),
            _ => None,
        },
        Family::Rule34us => match param("r").as_deref() {
            Some("posts/view") => post(&param("id")?),
            Some("posts/index") => tags(param("q")),
            _ => None,
        },
        Family::Shimmie => match (seg(0), seg(1)) {
            ("post", "view") => post(seg(2)),
            ("post", "list") if !seg(2).is_empty() && segs.len() >= 3 => tags(Some(decode(seg(2)))),
            _ => None,
        },
        // /posts/<id>, /post/show/<id>, /posts?tags=…, /post?tags=…, /?tags=…
        _ => match (seg(0), seg(1)) {
            ("posts" | "post", "show") => post(seg(2)),
            ("posts" | "post", id) if !id.is_empty() => post(id),
            ("posts" | "post" | "", "") => tags(param("tags")),
            _ => None,
        },
    }
}

pub async fn search_posts(
    http: &crate::http::Http,
    b: Booru,
    acct: &BooruAccount,
    search: &str,
    cursor: Option<&str>,
) -> Result<(Vec<BooruPost>, Option<String>)> {
    let base = b.api_base();
    // One post by its id (a pasted post link), where the search can't say it.
    let exact_id = search.trim().strip_prefix("id:").filter(|i| !i.is_empty() && i.chars().all(|c| c.is_ascii_alphanumeric()));
    if let Some(id) = exact_id {
        match b.family() {
            Family::Sankaku | Family::Rule34us | Family::Rule34xyz | Family::Gelbooru01 => {
                if cursor.is_some() {
                    return Ok((Vec::new(), None));
                }
                return Ok((full_post(http, b, acct, id).await?.into_iter().collect(), None));
            }
            Family::Shimmie => return Box::pin(search_posts(http, b, acct, &format!("id={id}"), cursor)).await,
            _ => {}
        }
    }
    if b.family() == Family::Rule34us {
        // Deep pages by post id ("id:<N" after the search), as gallery-dl.
        let q = match cursor {
            Some(c) => rule34us_page_query(search, c.parse().map_err(|_| Error::other("Invalid Rule34.us cursor"))?),
            None => search.trim().to_string(),
        };
        let v = get(http, b, acct, &format!("{base}/index.php?r=posts/index&q={}", urlencoding::encode(&q)), &[]).await?;
        let posts = v.as_str().map(|h| parse_r34us_list(b, h)).unwrap_or_default();
        let next = (posts.len() >= R34US_PAGE).then(|| posts.iter().filter_map(|p| p.id.parse::<i64>().ok()).min()).flatten();
        return Ok((posts, next.map(|n| n.to_string())));
    }
    if b.family() == Family::Gelbooru01 {
        let pid: i64 = cursor.and_then(|c| c.parse().ok()).unwrap_or(0);
        let v = get(http, b, acct, &g01_list_url(b, search, pid), &[]).await?;
        let posts = v.as_str().map(|h| parse_g01_list(b, h)).unwrap_or_default();
        let next = (posts.len() >= G01_PAGE).then(|| (pid + G01_PAGE as i64).to_string());
        return Ok((posts, next));
    }
    if b.family() == Family::Rule34xyz {
        // The cursor: "{skip}:{the API's cursor}".
        let (skip, api_cursor) = match cursor.and_then(|c| c.split_once(':')) {
            Some((s, c)) => (s.parse::<i64>().unwrap_or(0), Some(c.to_string())),
            None => (0, None),
        };
        let tags: Vec<String> = search.split_whitespace().map(|t| t.replace('_', " ")).collect();
        // The site's own request (December 2026): camelCase fields, paged by
        // skip; the older capitalised fields were ignored (every search gave
        // the front page).
        let _ = api_cursor;
        let body = serde_json::json!({
            "skip": skip, "take": R34XYZ_PAGE, "countTotal": false, "checkHasMore": true, "filterAi": false, "sortBy": 0,
            "includeTags": tags,
        });
        let v = post_json(http, b, &format!("{base}/api/v2/post/search/root"), &body).await?;
        let items = v.get("items").and_then(Value::as_array)
            .ok_or_else(|| Error::other("Rule34.xyz response has no posts array"))?;
        let posts: Vec<BooruPost> = items.iter().filter_map(|p| parse_r34xyz(b, p)).collect();
        let more = v.get("hasMore").and_then(Value::as_bool).unwrap_or(items.len() as i64 >= R34XYZ_PAGE);
        if posts.len() != items.len() || (more && items.is_empty()) {
            return Err(Error::other("Rule34.xyz returned an incomplete search page"));
        }
        let next = more.then(|| format!("{}:", skip + items.len() as i64));
        return Ok((posts, next));
    }
    if b.family() == Family::Sankaku {
        if b.key() == "sankaku" {
            if let Some(range) = search.trim().strip_prefix("id_range:").filter(|r|
                (!r.is_empty() && r.bytes().all(|c| c.is_ascii_digit())) ||
                r.split_once("..").is_some_and(|(lo,hi)| !lo.is_empty() && !hi.is_empty()
                    && lo.bytes().all(|c| c.is_ascii_digit()) && hi.bytes().all(|c| c.is_ascii_digit())))
            {
                return crate::booru_scan_windows::browse_legacy(http, b, acct, range, cursor).await;
            }
        }
        if b.key() == "idolcomplex" {
            if let Some(day) = search.trim().strip_prefix("date:").and_then(|s| s.strip_suffix("T00:00")) {
                if chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d")
                    .is_ok_and(|d| d < chrono::Utc::now().date_naive()) {
                    return crate::booru_scan_windows::browse_day(http, b, acct, day, cursor).await;
                }
            }
        }
        let v = complex_keyset_response(http, b, acct, search, cursor).await?;
        let posts = v.get("data").and_then(Value::as_array).into_iter().flatten().filter_map(|p| parse_sankaku(b, p)).collect();
        let next = v.pointer("/meta/next").and_then(Value::as_str).filter(|n| !n.is_empty()).map(str::to_string);
        return Ok((posts, next));
    }
    if b.family() == Family::Shimmie {
        let n: u32 = cursor.and_then(|c| c.parse().ok()).unwrap_or(1);
        let path = if search.trim().is_empty() {
            format!("{base}/post/list/{n}")
        } else {
            format!("{base}/post/list/{}/{n}", shimmie_tags(search))
        };
        let v = get(http, b, acct, &path, &[]).await?;
        let Some(html) = v.as_str() else { return Ok((Vec::new(), None)) };
        // A search with one match goes straight to its post.
        if let Some(p) = parse_shimmie_view(b, html) {
            return Ok((vec![p], None));
        }
        let posts = parse_shimmie_list(b, html);
        let more = html.contains(&format!("/{}\">Next<", n + 1)) || html.contains(&format!("/{}'>Next<", n + 1));
        return Ok((posts.clone(), (more && !posts.is_empty()).then(|| (n + 1).to_string())));
    }
    let mut q = vec![("tags", listing_tags(b.key(), search))];
    let mut page_size = listing_page_size(b.key());
    // Danbooru and e621 page by post id ("b123": before post 123), which
    // goes deep; the others by page number.
    let numbered = match b.family() {
        Family::Danbooru | Family::E621 => {
            if let Some(c) = cursor {
                q.push(("page", c.to_string()));
            }
            None
        }
        Family::Moebooru | Family::Shimmie | Family::Rule34us | Family::Rule34xyz | Family::Sankaku | Family::Gelbooru01 => {
            let (n, size) = numbered_listing_page(b.key(), 1, cursor);
            page_size = size;
            q.push(("page", n.to_string()));
            Some(n)
        }
        Family::Gelbooru => {
            let (n, size) = numbered_listing_page(b.key(), 0, cursor);
            page_size = size;
            q.extend([
                ("page", "dapi".to_string()),
                ("s", "post".to_string()),
                ("q", "index".to_string()),
                ("json", "1".to_string()),
                ("pid", n.to_string()),
            ]);
            Some(n)
        }
    };
    let url = match b.family() {
        Family::Danbooru | Family::E621 => format!("{base}/posts.json"),
        Family::Moebooru | Family::Shimmie | Family::Rule34us | Family::Rule34xyz | Family::Sankaku | Family::Gelbooru01 => format!("{base}/post.json"),
        Family::Gelbooru => format!("{base}/index.php"),
    };
    q.push(("limit", page_size.to_string()));
    let v = get(http, b, acct, &url, &q).await?;
    let list = match v.get("posts").or_else(|| v.get("post")).unwrap_or(&v).as_array() {
        Some(list) => list.as_slice(),
        None if b.family() == Family::Gelbooru && v.get("@attributes").and_then(|a| int(a,"count")) == Some(0) => &[],
        None => return Err(Error::other(format!("{} returned no JSON posts array", b.host()))),
    };
    let none = HashMap::new();
    let posts: Vec<BooruPost> = list
        .iter()
        .filter_map(|p| {
            let one = Value::Array(vec![p.clone()]);
            match b.family() {
                Family::Danbooru => parse_danbooru(b, &one),
                Family::Gelbooru => parse_gelbooru(b, &one, &none, &b.fam().tag_types),
                Family::E621 => parse_e621(b, &one, &none),
                Family::Moebooru => parse_moebooru(b, &one, &none),
                Family::Shimmie | Family::Rule34us | Family::Rule34xyz | Family::Sankaku | Family::Gelbooru01 => None,
            }
        })
        .collect();
    if posts.len() != list.len() {
        return Err(Error::other(format!("{} returned an incomplete post listing", b.host())));
    }
    let next = match numbered {
        Some(n) => next_numbered_listing_page(n, page_size, list.len()),
        None if exact_id.is_none() && (list.len() >= page_size || (page_size > 100 && !list.is_empty())) => {
            let lowest = list.iter().filter_map(id_of).filter_map(|i| i.parse::<i64>().ok()).min();
            let next = lowest.and_then(|id| next_id_listing_page(id, cursor));
            if next.is_none() && page_size > 100 {
                return Err(Error::other(format!("{} returned a listing that did not advance", b.host())));
            }
            next
        }
        None => None,
    };
    Ok((posts, next))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrowseCache {
    Normal,
    Cached,
    Missing,
}

fn browse_cache(search: &str) -> (BrowseCache, String) {
    let mut mode = BrowseCache::Normal;
    let words = search.split_whitespace().filter(|word| {
        if word.eq_ignore_ascii_case("cache:yes") {
            mode = BrowseCache::Cached;
        } else if word.eq_ignore_ascii_case("cache:no") {
            mode = BrowseCache::Missing;
        } else {
            return true;
        }
        false
    }).collect::<Vec<_>>();
    // Leave provider-specific whitespace handling unchanged for plain searches.
    let query = if mode == BrowseCache::Normal { search.trim().to_owned() } else { words.join(" ") };
    (mode, query)
}

#[derive(Default)]
struct LocalBrowse {
    ids: Vec<String>,
    low: Option<i64>,
    high: Option<i64>,
    tags: Vec<(bool, String)>,
}

impl LocalBrowse {
    fn parse(query: &str) -> Result<Self> {
        let mut out = Self::default();
        for word in query.split_whitespace() {
            let Some(id) = word.strip_prefix("id:").or_else(|| word.strip_prefix("id=")) else {
                let exclude = word.starts_with('-');
                let tag = word.strip_prefix('-').unwrap_or(word);
                if !tag.is_empty() {
                    out.tags.push((exclude, tag.replace('_', " ").to_lowercase()));
                }
                continue;
            };
            let parse = |n: &str| n.parse::<i64>().ok().filter(|n| *n >= 0)
                .ok_or_else(|| Error::other(format!("Unsupported cached post ID expression: {word}")));
            let mut low = None;
            let mut high = None;
            if let Some((a, b)) = id.split_once("..") {
                if a.is_empty() && b.is_empty() { return Err(Error::other("Empty cached post ID range")); }
                if !a.is_empty() { low = Some(parse(a)?); }
                if !b.is_empty() { high = Some(parse(b)?); }
            } else if let Some(b) = id.strip_prefix("<=") {
                high = Some(parse(b)?);
            } else if let Some(a) = id.strip_prefix(">=") {
                low = Some(parse(a)?);
            } else if let Some(b) = id.strip_prefix('<').or_else(|| id.strip_suffix('<')) {
                high = Some(parse(b)?.saturating_sub(1));
            } else if let Some(a) = id.strip_prefix('>').or_else(|| id.strip_suffix('>')) {
                let n = parse(a)?;
                if let Some(next) = n.checked_add(1) { low = Some(next); }
                else { low = Some(i64::MAX); high = Some(i64::MIN); }
            } else if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                out.ids.push(id.into());
            } else {
                return Err(Error::other(format!("Unsupported cached post ID expression: {word}")));
            }
            if let Some(n) = low { out.low = Some(out.low.map_or(n, |old| old.max(n))); }
            if let Some(n) = high { out.high = Some(out.high.map_or(n, |old| old.min(n))); }
        }
        Ok(out)
    }
}

/// Use the same compact/uncompressed cache views as hash lookup. A text
/// cursor lets SQLite seek within the existing (board, post ID) index.
fn cached_browse_posts(
    conn: &r2d2_sqlite::rusqlite::Connection, b: Booru, query: &str, at: Option<&str>,
) -> Result<(Vec<BooruPost>, Option<String>)> {
    let q = LocalBrowse::parse(query)?;
    let mut st = conn.prepare_cached(
        "SELECT p.post_id, p.url, p.md5, t.tags, p.sources, p.file_url, p.width, p.height,
                p.via_hydrus, p.hidden, p.preview_url, p.sample_url
           FROM booru_posts_read p JOIN booru_post_tags_read t
             ON t.booru = p.booru AND t.post_id = p.post_id
          WHERE p.booru = ?1 AND p.post_id < ?2
            AND NOT EXISTS (SELECT 1 FROM json_each(?3) id WHERE id.value != p.post_id)
            AND ((?4 IS NULL AND ?5 IS NULL) OR (
                 p.post_id NOT GLOB '*[^0-9]*'
                 AND (?4 IS NULL OR CAST(p.post_id AS INTEGER) >= ?4)
                 AND (?5 IS NULL OR CAST(p.post_id AS INTEGER) <= ?5)))
            AND NOT EXISTS (
                SELECT 1 FROM json_each(?6) term
                 WHERE json_extract(term.value, '$[0]') = EXISTS (
                    SELECT 1 FROM json_each(t.tags) tag
                     WHERE lower(tag.value) = json_extract(term.value, '$[1]')
                        OR (instr(json_extract(term.value, '$[1]'), ':') = 0 AND
                            instr(tag.value, ':') > 0 AND
                            lower(substr(tag.value, instr(tag.value, ':') + 1)) = json_extract(term.value, '$[1]'))
                 )
            )
          ORDER BY p.post_id DESC LIMIT ?7",
    )?;
    let rows = st.query_map(params![b.key(), at.unwrap_or("\u{10ffff}"), serde_json::to_string(&q.ids)?,
        q.low, q.high, serde_json::to_string(&q.tags)?, (PAGE + 1) as i64], |r| {
        let id: String = r.get(0)?;
        Ok(BooruPost {
            page_file: false,
            booru: b,
            url: r.get::<_, Option<String>>(1)?.unwrap_or_else(|| b.post_url(&id)),
            id,
            md5: r.get(2)?,
            tags: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
            sources: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
            file_url: r.get(5)?,
            width: r.get(6)?,
            height: r.get(7)?,
            via_hydrus: r.get(8)?,
            hidden: r.get(9)?,
            created: None,
            preview_url: r.get(10)?,
            sample_url: r.get(11)?,
            file_type: None,
        })
    })?;
    let mut items = rows.collect::<std::result::Result<Vec<_>, _>>()?;
    let more = items.len() > PAGE;
    items.truncate(PAGE);
    let next = if more { items.last().map(|p| p.id.clone()) } else { None };
    Ok((items, next))
}

/// Classify each result against the local cache immediately before it is
/// saved. A duplicate ID in a provider page is emitted only once.
fn save_browse_page(
    conn: &mut r2d2_sqlite::rusqlite::Connection, posts: Vec<BooruPost>, missing: bool,
) -> Result<Vec<BooruPost>> {
    if posts.is_empty() { return Ok(posts); }
    let tx = conn.transaction_with_behavior(if missing {
        r2d2_sqlite::rusqlite::TransactionBehavior::Immediate
    } else {
        r2d2_sqlite::rusqlite::TransactionBehavior::Deferred
    })?;
    let mut fresh = Vec::new();
    let mut found = tx.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM booru_posts WHERE booru = ?1 AND post_id = ?2)",
    )?;
    for post in posts {
        let keep = !missing || !found.query_row(params![post.booru.key(), post.id], |r| r.get::<_, bool>(0))?;
        save_post(&tx, &post, None)?;
        if keep { fresh.push(post); }
    }
    drop(found);
    tx.commit()?;
    Ok(fresh)
}

/// A regular live page is useful even if its recoverable cache write
/// briefly loses to another writer. Missing-only browsing remains atomic.
fn save_live_browse_page(
    conn: &mut r2d2_sqlite::rusqlite::Connection, b: Booru, posts: Vec<BooruPost>, checked: Option<i64>,
) -> Result<Vec<BooruPost>> {
    let empty = posts.is_empty();
    conn.busy_timeout(std::time::Duration::from_millis(500))?;
    let saved = save_browse_page(conn, posts.clone(), false);
    let result = match saved {
        Ok(saved) => {
            if let Some(id) = checked {
                if let Err(e) = crate::booru_fill::record_completed_gap_check(conn, b.key(), id, id, empty, crate::db::now()) {
                    log::debug!("could not record this gap check: {e}");
                }
            }
            Ok(saved)
        }
        Err(Error::Db(ref e)) if crate::db::is_busy(e) => {
            log::debug!("database busy; showing live Booru results without a cache update");
            Ok(posts)
        }
        Err(e) => Err(e),
    };
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    result
}

#[cfg(test)]
mod browse_cache_tests {
    use super::*;

    fn fixture(b: Booru, id: i32, tags: &[&str]) -> BooruPost {
        let id = id.to_string();
        BooruPost {
            booru: b, url: b.post_url(&id), id, md5: Some("same-bytes".into()),
            tags: tags.iter().map(|s| s.to_string()).collect(), sources: Vec::new(),
            file_url: None, width: None, height: None, via_hydrus: false,
            preview_url: None, sample_url: None, hidden: None,
            created: None, file_type: None, page_file: false,
        }
    }

    #[test]
    fn live_browse_stays_usable_during_a_writer_lock() {
        let root = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&root.path().join("cache.db")).unwrap();
        let mut writer = db.conn().unwrap();
        let mut reader = db.conn().unwrap();
        let b = Booru::parse("danbooru").unwrap();
        let tx = writer.write_transaction().unwrap();
        tx.execute("INSERT INTO settings(key,value) VALUES ('fixture-lock','1')", []).unwrap();
        let page = save_live_browse_page(&mut reader, b, vec![fixture(b, 15, &["artist"])], Some(15)).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(reader.query_row("SELECT COUNT(*) FROM booru_posts", [], |r| r.get::<_,i64>(0)).unwrap(), 0);
        assert_eq!(reader.query_row("PRAGMA busy_timeout", [], |r| r.get::<_,i64>(0)).unwrap(), 10000);
        tx.commit().unwrap();
        let saved = save_live_browse_page(&mut reader, b, page, Some(15)).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(reader.query_row("SELECT COUNT(*) FROM booru_posts", [], |r| r.get::<_,i64>(0)).unwrap(), 1);
    }

    #[test]
    fn refreshing_identical_packed_post_preserves_dictionary_and_export_generation() {
        let root = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&root.path().join("cache.db")).unwrap();
        let conn = db.conn().unwrap();
        crate::booru_tag_store::repack(&conn, false).unwrap();
        let b = Booru::parse("danbooru").unwrap();
        let mut p = fixture(b, 15, &["creator:fixture", "meta:fixture"]);
        p.md5 = Some("a".repeat(32));
        p.file_url = Some(format!("https://example.invalid/{}.jpg", p.md5.as_ref().unwrap()));
        conn.execute("INSERT INTO booru_contribution_tracking(site) VALUES (?1)", [b.key()]).unwrap();
        save_post(&conn, &p, None).unwrap();
        conn.execute("INSERT INTO booru_url_patterns(id,prefix,suffix,sharded) VALUES (1,'https://example.invalid/','.jpg',0)", []).unwrap();
        conn.execute("UPDATE booru_posts SET file_url=CAST(1 AS BLOB) WHERE post_id='15'", []).unwrap();
        let generation = || conn.query_row("SELECT generation FROM booru_contribution_generations WHERE site=?1 AND bucket=0",
            [b.key()], |r| r.get::<_,i64>(0)).unwrap();
        let before = generation();
        save_post(&conn, &p, None).unwrap();
        assert_eq!(generation(), before);
        assert_eq!(conn.query_row("SELECT typeof(file_url) FROM booru_posts WHERE post_id='15'", [], |r| r.get::<_,String>(0)).unwrap(), "blob");
        assert_eq!(conn.query_row("SELECT SUM(uses) FROM booru_tag_names", [], |r| r.get::<_,i64>(0)).unwrap(), 2);
        p.tags.push("series:new".into());
        p.md5 = Some("b".repeat(32));
        p.file_url = Some(format!("https://example.invalid/{}.jpg", p.md5.as_ref().unwrap()));
        save_post(&conn, &p, None).unwrap();
        assert!(generation() > before);
        let tags: String = conn.query_row("SELECT tags FROM booru_post_tags_read WHERE booru=?1 AND post_id='15'", [b.key()], |r| r.get(0)).unwrap();
        assert_eq!(serde_json::from_str::<Vec<String>>(&tags).unwrap(), p.tags);
        assert_eq!(conn.query_row("SELECT file_url FROM booru_posts_read WHERE post_id='15'", [], |r| r.get::<_,String>(0)).unwrap(), p.file_url.unwrap());
        assert_eq!(conn.query_row("SELECT SUM(uses) FROM booru_tag_names", [], |r| r.get::<_,i64>(0)).unwrap(), 3);
    }

    #[test]
    fn cache_tokens_leave_the_provider_query_alone() {
        assert_eq!(browse_cache(" some_tag  other_tag "), (BrowseCache::Normal, "some_tag  other_tag".into()));
        assert_eq!(browse_cache("cache:YES creator:some_artist cache:no id:<9 id:3>"),
            (BrowseCache::Missing, "creator:some_artist id:<9 id:3>".into()));
        let local = LocalBrowse::parse("id:1..99 id:<9 id:3> some_artist -meta:test").unwrap();
        assert_eq!((local.low, local.high), (Some(4), Some(8)));
        assert_eq!(local.tags, [(false, String::from("some artist")), (true, String::from("meta:test"))]);
        assert!(LocalBrowse::parse("id:1..bad").is_err());
    }

    #[test]
    fn cached_search_matches_tags_ranges_and_pages_in_both_storage_modes() {
        let temp = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&temp.path().join("cache.db")).unwrap();
        let mut conn = db.conn().unwrap();
        let board = Booru::parse("gelbooru").unwrap();
        let other = Booru::parse("danbooru").unwrap();
        for packed in [false, true] {
            if packed { crate::booru_tag_store::repack(&conn, false).unwrap(); }
            let results = save_browse_page(&mut conn, (100..=175)
                .map(|id| fixture(board, id, &["creator:some artist"]))
                .chain([fixture(board, 303, &["meta:test", "creator:some artist"]), fixture(other, 161, &["creator:some artist"])])
                .collect(), false).unwrap();
            assert_eq!(results.len(), 78);
            let (page, cursor) = cached_browse_posts(&conn, board, "some_artist -meta:test id:100..399", None).unwrap();
            assert_eq!(page.len(), PAGE);
            assert!(page.iter().all(|p| p.booru == board && p.id != "303"));
            let (last, end) = cached_browse_posts(&conn, board, "some_artist -meta:test id:100..399", cursor.as_deref()).unwrap();
            assert_eq!(last.len(), 76 - PAGE);
            assert!(last.iter().all(|p| !page.iter().any(|seen| seen.id == p.id)));
            assert!(end.is_none());
            let (exact, _) = cached_browse_posts(&conn, board, "creator:some_artist id:161", None).unwrap();
            assert_eq!(exact.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["161"]);
            assert_eq!(exact[0].tags, ["creator:some artist"]);
        }
    }

    #[test]
    fn missing_search_uses_board_and_id_before_saving_each_page() {
        let temp = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&temp.path().join("cache.db")).unwrap();
        let mut conn = db.conn().unwrap();
        let board = Booru::parse("gelbooru").unwrap();
        let other = Booru::parse("danbooru").unwrap();
        save_browse_page(&mut conn, vec![fixture(board, 10, &[])], false).unwrap();
        let first = save_browse_page(&mut conn, vec![
            fixture(board, 10, &[]), fixture(other, 10, &[]), fixture(board, 11, &[]), fixture(board, 11, &[]),
        ], true).unwrap();
        let second = save_browse_page(&mut conn, vec![fixture(board, 11, &[]), fixture(board, 12, &[])], true).unwrap();
        assert_eq!(first.iter().map(|p| (p.booru, p.id.as_str())).collect::<Vec<_>>(), [(other, "10"), (board, "11")]);
        assert_eq!(second.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["12"]);
        let fresh = save_browse_page(&mut conn, vec![fixture(other, 10, &[]), fixture(board, 11, &[]), fixture(board, 12, &[])], true).unwrap();
        assert!(fresh.is_empty());
    }
}

impl Core {
    fn creator_booru_rows(&self, service: &str, creator_id: &str) -> Result<HashMap<Booru, CreatorBooru>> {
        crate::creator_profiles::ensure_creator_profile_alias(self,service,creator_id)?;
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            // A booru that gives no count (rule34.xyz): the posts listed, once
            // every page has been listed.
            "SELECT c.booru, c.search, c.source,
                    COALESCE(c.count, CASE WHEN c.indexed_at IS NOT NULL THEN
                        (SELECT COUNT(*) FROM booru_creator_posts p
                         WHERE p.service = c.service AND p.creator_id = c.creator_id AND p.booru = c.booru) END),
                    c.checked_at
             FROM booru_creators c WHERE c.service = ?1 AND c.creator_id = ?2",
        )?;
        let rows = st
            .query_map(params![service, creator_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<i64>>(3)?, r.get::<_, i64>(4)?))
            })?
            .flatten()
            .filter_map(|(k, search, source, count, checked_at)| {
                let b = Booru::parse(&k)?;
                Some((b, CreatorBooru { booru: b, url: search.as_deref().map(|q| b.search_url(q)), search, source, count, checked_at, progress: None }))
            })
            .collect();
        Ok(rows)
    }

    fn save_creator_booru(&self, service: &str, creator_id: &str, r: &CreatorBooru) -> Result<()> {
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        if let Some(q)=r.search.as_deref() {
            if crate::creator_profiles::query_blocked(&tx,service,creator_id,r.booru.key(),q)? {
                if r.source=="user" { return Err(crate::error::Error::other("This creator query is blacklisted")); }
                return Ok(());
            }
        }
        let old: Option<(Option<String>, Option<i64>,String)> = tx.query_row(
            "SELECT search,indexed_at,source FROM booru_creators WHERE service=?1 AND creator_id=?2 AND booru=?3",
            params![service,creator_id,r.booru.key()],|x|Ok((x.get(0)?,x.get(1)?,x.get(2)?))
        ).optional()?;
        // A background heuristic started before a sync or edit must not
        // overwrite a reviewed mapping or newer local explicit choice.
        if old.as_ref().is_some_and(|(q,_,src)|
            matches!(src.as_str(),"user"|"shared") && (q!=&r.search || src!=&r.source)) { return Ok(()); }
        let indexed_at=match old {
            Some((search,at,_)) if search==r.search => at,
            Some(_) => {
                tx.execute("DELETE FROM booru_creator_posts WHERE service=?1 AND creator_id=?2 AND booru=?3",
                    params![service,creator_id,r.booru.key()])?;
                None
            }
            None => None,
        };
        tx.execute("INSERT OR REPLACE INTO booru_creators(service,creator_id,booru,search,source,count,checked_at,indexed_at)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![service,creator_id,r.booru.key(),r.search,r.source,r.count,r.checked_at,indexed_at])?;
        tx.commit()?;
        Ok(())
    }

    /// Per booru, how much of the creator's listed posts is downloaded.
    fn creator_booru_progress(&self, service: &str, creator_id: &str) -> Result<HashMap<Booru, BooruProgress>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT c.booru, c.indexed_at IS NOT NULL,
               (SELECT COUNT(*) FROM booru_creator_posts cp JOIN booru_posts p ON p.booru = cp.booru AND p.post_id = cp.post_id
                WHERE cp.service = c.service AND cp.creator_id = c.creator_id AND cp.booru = c.booru
                  AND p.file_url IS NOT NULL
                  AND NOT EXISTS (SELECT 1 FROM booru_blocked x WHERE (x.booru = p.booru AND x.post_id = p.post_id)
                                  OR (p.md5 IS NOT NULL AND x.md5 = p.md5))
                  AND NOT EXISTS (SELECT 1 FROM blocked_files x WHERE p.md5 IS NOT NULL AND x.md5 = p.md5)),
               (SELECT COUNT(*) FROM booru_creator_posts cp JOIN booru_posts p ON p.booru = cp.booru AND p.post_id = cp.post_id
                WHERE cp.service = c.service AND cp.creator_id = c.creator_id AND cp.booru = c.booru
                  AND (EXISTS (SELECT 1 FROM library_files l WHERE l.md5 = p.md5 AND l.missing_at IS NULL)
                       OR (p.sha256 IS NOT NULL
                           AND EXISTS (SELECT 1 FROM library_files l WHERE l.sha256 = p.sha256 AND l.missing_at IS NULL))))
             FROM booru_creators c WHERE c.service = ?1 AND c.creator_id = ?2",
        )?;
        let rows = st
            .query_map(params![service, creator_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))
            })?
            .flatten()
            .filter_map(|(k, indexed, downloadable, have)| {
                Some((Booru::parse(&k)?, BooruProgress { have, downloadable: downloadable.max(have), indexed }))
            })
            .collect();
        Ok(rows)
    }

    /// The creator on each booru that's on, as last checked.
    pub fn creator_boorus(&self, service: &str, creator_id: &str) -> Result<Vec<CreatorBooru>> {
        let mut rows = self.creator_booru_rows(service, creator_id)?;
        let mut progress = self.creator_booru_progress(service, creator_id)?;
        for (b, r) in rows.iter_mut() {
            if r.search.is_some() {
                r.progress = progress.remove(b);
            }
        }
        Ok(self
            .settings()
            .boorus
            .active()
            .into_iter()
            .map(|b| {
                rows.remove(&b).unwrap_or(CreatorBooru {
                    booru: b,
                    search: None,
                    source: "unchecked".into(),
                    count: None,
                    url: None,
                    checked_at: 0,
                    progress: None,
                })
            })
            .collect())
    }

    /// The artist tags of the creator's files found on the boorus: per
    /// booru, the most used first.
    fn creator_file_tags(&self, service: &str, creator_id: &str) -> Result<HashMap<Booru, Vec<(String, usize)>>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT DISTINCT p.booru, p.post_id, p.tags FROM library_files l
             JOIN booru_checks c ON c.md5 = lower(l.md5) AND c.post_id IS NOT NULL
             JOIN booru_post_tags_read p ON p.booru = c.booru AND p.post_id = c.post_id
             WHERE l.service = ?1 AND l.creator_id = ?2 AND l.md5 IS NOT NULL",
        )?;
        let mut per: HashMap<Booru, HashMap<String, usize>> = HashMap::new();
        for (k, _, tags) in st
            .query_map(params![service, creator_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
            .flatten()
        {
            let Some(b) = Booru::parse(&k) else { continue };
            let tags: Vec<String> = serde_json::from_str(&tags).unwrap_or_default();
            for t in tags {
                let Some(name) = t.strip_prefix("creator:") else { continue };
                if NOT_ARTISTS.contains(&name) {
                    continue;
                }
                *per.entry(b).or_default().entry(name.replace(' ', "_")).or_default() += 1;
            }
        }
        Ok(per
            .into_iter()
            .map(|(b, m)| {
                let mut v: Vec<(String, usize)> = m.into_iter().collect();
                v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                (b, v)
            })
            .collect())
    }

    /// Find (or check again) the creator on the boorus that are on: their
    /// artist tag among their files found there, else one found on another
    /// booru, else their name, when the booru has it as an artist; and how
    /// many posts it finds. Kept a few days; a search set by hand stays.
    pub async fn creator_boorus_refresh(&self, service: &str, creator_id: &str, names: &[String], force: bool) -> Result<Vec<CreatorBooru>> {
        let s = self.settings().boorus;
        let stored = self.creator_booru_rows(service, creator_id)?;
        let file_tags = self.creator_file_tags(service, creator_id)?;
        let mut all: HashMap<String, usize> = HashMap::new();
        for list in file_tags.values() {
            for (t, n) in list {
                *all.entry(t.clone()).or_default() += n;
            }
        }
        let mut others: Vec<(String, usize)> = all.into_iter().collect();
        others.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        others.truncate(3);
        let others: Vec<String> = others.into_iter().map(|x| x.0).collect();
        let guesses = name_guesses(names);
        let jobs = s.active().into_iter().map(|b| {
            let old = stored.get(&b).cloned();
            let acct = s.account(b);
            let own = file_tags.get(&b).and_then(|l| l.first()).map(|x| x.0.clone());
            let (others, guesses) = (&others, &guesses);
            async move {
                let kept = old.as_ref().map(|o| o.source.as_str());
                let fresh = old.as_ref().is_some_and(|o| o.checked_at > now() - CREATOR_RECHECK_SECS);
                // Their files found there say better than a guess.
                let better = own.is_some() && !matches!(kept, Some("user" | "files" | "shared"));
                if (fresh && !force && !better) || resting(b) {
                    return Ok(());
                }
                let (search, source) = match (&old, own) {
                    (Some(o), _) if o.source == "user" => (o.search.clone(), "user"),
                    (Some(o), _) if o.source == "shared" => (o.search.clone(), "shared"),
                    (_, Some(t)) => (Some(t), "files"),
                    _ => {
                        let mut found = (None, "none");
                        for t in others.iter().chain(guesses.iter()) {
                            if crate::creator_profiles::query_blocked(&*self.db.conn()?,service,creator_id,b.key(),t)? { continue; }
                            if let Some(a) = artist_tag(&self.http, b, &acct, t).await? {
                                if crate::creator_profiles::query_blocked(&*self.db.conn()?,service,creator_id,b.key(),&a)? { continue; }
                                found = (Some(a), if others.contains(t) { "other" } else { "name" });
                                break;
                            }
                        }
                        found
                    }
                };
                let count = match &search {
                    Some(q) => post_count(&self.http, b, &acct, q).await?,
                    None => None,
                };
                let row = CreatorBooru {
                    booru: b,
                    url: search.as_deref().map(|q| b.search_url(q)),
                    search,
                    source: source.into(),
                    count,
                    checked_at: now(),
                    progress: None,
                };
                self.save_creator_booru(service, creator_id, &row)
            }
        });
        for r in futures_util::future::join_all(jobs).await {
            if let Err(e) = r {
                log::warn!("boorus: {e}");
            }
        }
        if let Err(e) = self.creator_boorus_spread(service, creator_id, force).await {
            log::warn!("boorus: {e}");
        }
        self.creator_boorus(service, creator_id)
    }

    /// A name found on one booru is tried on the boorus where nothing was
    /// found: as an artist tag, or else as any tag with posts. Once per
    /// newly found name (or when asked again).
    async fn creator_boorus_spread(&self, service: &str, creator_id: &str, force: bool) -> Result<()> {
        let s = self.settings().boorus;
        let rows = self.creator_booru_rows(service, creator_id)?;
        // Single-tag searches found or set elsewhere, newest first.
        let mut found: Vec<(String, i64)> = Vec::new();
        for r in rows.values() {
            if let Some(q) = r.search.as_deref().filter(|q| !q.contains(' ') && !q.contains(':')) {
                let q = q.to_lowercase();
                match found.iter_mut().find(|x| x.0 == q) {
                    Some(x) => x.1 = x.1.max(r.checked_at),
                    None => found.push((q, r.checked_at)),
                }
            }
        }
        if found.is_empty() {
            return Ok(());
        }
        found.sort_by(|a, b| b.1.cmp(&a.1));
        let jobs = s.active().into_iter().filter_map(|b| {
            let row = rows.get(&b)?;
            if row.search.is_some() || matches!(row.source.as_str(),"user"|"shared") || resting(b) {
                return None;
            }
            // Only names found since this booru was last asked.
            let names: Vec<String> = found
                .iter()
                .filter(|(_, at)| force || *at >= row.checked_at)
                .map(|(q, _)| q.clone())
                .collect();
            if names.is_empty() {
                return None;
            }
            let acct = s.account(b);
            Some(async move {
                let mut hit = None;
                for q in &names {
                    if crate::creator_profiles::query_blocked(&*self.db.conn()?,service,creator_id,b.key(),q)? { continue; }
                    if let Some(a) = artist_tag(&self.http, b, &acct, q).await? {
                        if crate::creator_profiles::query_blocked(&*self.db.conn()?,service,creator_id,b.key(),&a)? { continue; }
                        hit = Some(a);
                        break;
                    }
                    if post_count(&self.http, b, &acct, q).await?.is_some_and(|n| n > 0) {
                        hit = Some(q.clone());
                        break;
                    }
                }
                let count = match &hit {
                    Some(q) => post_count(&self.http, b, &acct, q).await?,
                    None => None,
                };
                if let Some(q) = &hit {
                    log::info!("{}: {creator_id} found as {q} (the name found on another booru)", b.host());
                }
                self.save_creator_booru(
                    service,
                    creator_id,
                    &CreatorBooru {
                        booru: b,
                        url: hit.as_deref().map(|q| b.search_url(q)),
                        source: if hit.is_some() { "other" } else { "none" }.into(),
                        search: hit,
                        count,
                        checked_at: now() + 1,
                        progress: None,
                    },
                )
            })
        });
        for r in futures_util::future::join_all(jobs).await {
            if let Err(e) = r {
                log::warn!("boorus: {e}");
            }
        }
        Ok(())
    }

    /// Set the creator's search on a booru by hand; empty: find it again.
    pub async fn set_creator_booru_search(
        &self,
        service: &str,
        creator_id: &str,
        b: Booru,
        search: Option<String>,
        names: &[String],
    ) -> Result<Vec<CreatorBooru>> {
        let search = search.map(|q| q.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|q| !q.is_empty());
        // An explicit replacement/removal is authoritative negative
        // feedback for the previous query. Do it atomically, then let the
        // normal refresh count the new query or find a different one.
        {
            let mut conn=self.db.conn()?;
            let tx=conn.write_transaction()?;
            if let Some(q)=search.as_deref() {
                if crate::creator_profiles::query_blocked(&tx,service,creator_id,b.key(),q)? {
                    return Err(crate::error::Error::other("This creator query is blacklisted"));
                }
            }
            let old:Option<String>=tx.query_row("SELECT search FROM booru_creators
                WHERE service=?1 AND creator_id=?2 AND booru=?3",
                params![service,creator_id,b.key()],|r|r.get::<_,Option<String>>(0)).optional()?.flatten();
            if let Some(old)=old.as_ref().filter(|q|Some(q.as_str())!=search.as_deref()) {
                crate::creator_profiles::remember_local_block(&tx,service,creator_id,b.key(),old)?;
            }
            if old!=search || search.is_none() {
                tx.execute("DELETE FROM booru_creator_posts WHERE service=?1 AND creator_id=?2 AND booru=?3",
                    params![service,creator_id,b.key()])?;
                tx.execute("DELETE FROM booru_creators WHERE service=?1 AND creator_id=?2 AND booru=?3",
                    params![service,creator_id,b.key()])?;
            }
            if let Some(q)=search.as_deref() {
                tx.execute("INSERT INTO booru_creators(service,creator_id,booru,search,source,checked_at)
                    VALUES(?1,?2,?3,?4,'user',0) ON CONFLICT(service,creator_id,booru)
                    DO UPDATE SET search=excluded.search,source='user',checked_at=0",params![service,creator_id,b.key(),q])?;
            }
            crate::creator_profiles::reconcile_accounts(&tx,&[(service.into(),creator_id.into())])?;
            tx.commit()?;
        }
        self.creator_boorus_refresh(service, creator_id, names, false).await
    }

    /// When this provider has an existing Danbooru profile check, test a
    /// replacement before persisting it. Password logins already check at sign-in.
    pub(crate) async fn validate_replacement_booru_keys(&self, wanted: &crate::settings::Settings) -> Result<()> {
        let old = self.settings();
        for (board, account) in &wanted.boorus.sites {
            let Some(b) = Booru::parse(board).filter(|b| b.family() == Family::Danbooru && !b.def().no_account) else { continue };
            if account.api_key.is_empty() || account.api_key == crate::settings::BOORU_KEY_SAVED
                || old.boorus.sites.get(board).is_none_or(|previous| previous.api_key.is_empty()
                    || (previous.api_key == account.api_key && previous.user == account.user))
            {
                continue;
            }
            let refused = WHY.lock().get(&b).is_some_and(|why| why.contains("refused"));
            if resting(b) {
                if !refused {
                    return Err(Error::other(resting_text(b)));
                }
                // As in the existing Accounts profile check, allow a new
                // credential to be tried without waiting out the old refusal.
                NEXT.lock().remove(&b);
            }
            let candidate = BooruAccount { enabled: true, ..account.clone() };
            let req = get_request(&self.http, b, &candidate, &format!("{}/profile.json", b.api_base()), &[]);
            let _foreground = ForegroundRequest::start(b);
            turn(b).await;
            let response = self.http.send(req).await
                .map_err(|_| Error::other("Could not verify the replacement Booru key. Your saved key is unchanged."))?;
            let status = response.status().as_u16();
            if matches!(status, 429 | 503) {
                let msg = format!("{} is rate limiting ({status}): resting 10 minutes", b.host());
                rest(b, Duration::from_secs(10 * 60), &msg);
            }
            // Do not start an authentication cooldown for a working account
            // merely because the candidate key was invalid.
            if !(200..300).contains(&status)
                || !response.json::<Value>().await.ok().is_some_and(|v|
                    v["name"].as_str().is_some_and(|user| user.eq_ignore_ascii_case(&account.user)))
            {
                return Err(Error::other("Could not verify the replacement Booru key. Your saved key is unchanged."));
            }
            if refused {
                WHY.lock().remove(&b);
            }
        }
        Ok(())
    }

    /// A page of the creator's posts on a booru (their search there).
    /// The signed-in account on a Danbooru-family booru: its level and what
    /// that level allows. None for other boorus or without an account.
    pub async fn booru_account_info(&self, b: Booru, respect_cooldown: bool) -> Result<Option<BooruAccountInfo>> {
        let acct = self.settings().boorus.account(b);
        if resting(b) {
            // Refused before: the key may be fixed now, so ask once.
            // Rate limits and bot checks wait their time out.
            if !respect_cooldown && WHY.lock().get(&b).is_some_and(|w| w.contains("refused")) {
                NEXT.lock().remove(&b);
            } else {
                return Err(Error::other(resting_text(b)));
            }
        }
        if b.family() == Family::Shimmie && !acct.user.is_empty() && !acct.api_key.is_empty() {
            return shimmie_account(&self.http, b, &BooruAccount { enabled: true, ..acct }).await.map(Some);
        }
        if b.family() == Family::Sankaku && !acct.user.is_empty() && !acct.api_key.is_empty() {
            return sankaku_account(&self.http, b, &BooruAccount { enabled: true, ..acct }).await.map(Some);
        }
        if b.family() != Family::Danbooru || acct.user.is_empty() || acct.api_key.is_empty() {
            return Ok(None);
        }
        let v = get(&self.http, b, &BooruAccount { enabled: true, ..acct }, &format!("{}/profile.json", b.api_base()), &[]).await?;
        // A key that works again: stop resting from an earlier refusal.
        NEXT.lock().remove(&b);
        WHY.lock().remove(&b);
        let n = |k: &str| v.get(k).and_then(Value::as_f64).filter(|x| x.is_finite()).map(|x| x as i64);
        Ok(Some(BooruAccountInfo {
            name: v.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
            level: n("level").unwrap_or(0),
            level_name: v.get("level_string").and_then(Value::as_str).unwrap_or_default().to_string(),
            tag_limit: n("tag_query_limit"),
            timeout_ms: n("statement_timeout"),
        }))
    }

    pub async fn booru_creator_posts(&self, service: &str, creator_id: &str, b: Booru, cursor: Option<String>) -> Result<BooruPage> {
        let Some(search) = self.creator_booru_rows(service, creator_id)?.remove(&b).and_then(|r| r.search) else {
            return Ok(BooruPage { items: Vec::new(), next: None });
        };
        if resting(b) {
            return Err(Error::other(resting_text(b)));
        }
        let acct = self.settings().boorus.account(b);
        let (posts, next) = search_posts(&self.http, b, &acct, &search, cursor.as_deref()).await?;
        let db = self.db.clone();
        let tags = self.tag_blacklist(service, creator_id);
        let (service, creator_id) = (service.to_owned(), creator_id.to_owned());
        let finished = next.is_none();
        let items = tauri::async_runtime::spawn_blocking(move || {
            let mut conn = db.conn()?;
            index_posts(&mut conn, &service, &creator_id, b, &posts)?;
            if finished {
                // Paged through to the end: every post is listed (and counted).
                conn.execute(
                    "UPDATE booru_creators SET indexed_at = ?4 WHERE service = ?1 AND creator_id = ?2 AND booru = ?3",
                    params![service, creator_id, b.key(), now()],
                )?;
            }
            list_posts(&conn, posts, &tags)
        })
        .await
        .map_err(|e| Error::other(e.to_string()))??;
        Ok(BooruPage { items, next })
    }

    /// Browse: a tag search on one booru, or on every booru that is on
    /// (side by side, merged, each file once by MD5). The global and the
    /// boorus' own tag blacklists count here.
    pub async fn booru_browse(&self, search: &str, only: Option<Booru>, cursor: Option<String>) -> Result<BooruPage> {
        let (mode, search) = browse_cache(search);
        if mode == BrowseCache::Normal && search.is_empty() {
            return Ok(BooruPage { items: Vec::new(), next: None });
        }
        if mode == BrowseCache::Missing && self.http.network.is_paused() {
            return Err(Error::other("Searching for uncached posts requires the site. Network is paused."));
        }
        let search = search.as_str();
        let settings = self.settings().boorus;
        let tags = TagBlacklist::new(settings.blocked_tags.iter()).with_boorus(&settings);
        let tags = &tags;
        let one = |b: Booru, at: Option<String>| {
            let acct = settings.account(b);
            async move {
                let db = self.db.clone();
                let tags = (*tags).clone();
                let cached = mode == BrowseCache::Cached;
                let (posts, next) = if cached {
                    (Vec::new(), None)
                } else {
                    if resting(b) {
                        return Err(Error::other(resting_text(b)));
                    }
                    let exact = search.strip_prefix("id:").filter(|id| b.valid_post_id(id) && only.is_some());
                    let response = if let Some(id) = exact {
                        if at.is_some() {
                            Ok((Vec::new(), None))
                        } else {
                            browse_exact_post(&self.http, b, &acct, id).await.map(|p| (p.into_iter().collect(), None))
                        }
                    } else {
                        search_posts(&self.http, b, &acct, search, at.as_deref()).await
                    };
                    response.map_err(|error| {
                        if mode == BrowseCache::Missing && matches!(error, Error::Unreachable(_) | Error::Http(_)) {
                            Error::other(format!("Searching for uncached posts requires the site. {error}"))
                        } else {
                            error
                        }
                    })?
                };
                let search = search.to_owned();
                let result = tauri::async_runtime::spawn_blocking(move || {
                    let mut conn = db.conn()?;
                    let (posts, next) = if cached {
                        cached_browse_posts(&conn, b, &search, at.as_deref())?
                    } else {
                        let checked = (only.is_some() && at.is_none()).then(|| search.strip_prefix("id:"))
                            .flatten().and_then(|id| id.parse::<i64>().ok()).filter(|&id| id > 0);
                        let empty = posts.is_empty();
                        if mode == BrowseCache::Normal {
                            (save_live_browse_page(&mut conn, b, posts, checked)?, next)
                        } else {
                            let posts = save_browse_page(&mut conn, posts, true)?;
                            if let Some(id) = checked {
                                crate::booru_fill::record_completed_gap_check(&conn, b.key(), id, id, empty, crate::db::now())?;
                            }
                            (posts, next)
                        }
                    };
                    Ok::<_, Error>((list_posts(&conn, posts, &tags)?, next))
                })
                .await
                .map_err(|e| Error::other(e.to_string()))??;
                Ok::<_, Error>(result)
            }
        };
        if let Some(b) = only {
            let (items, next) = one(b, cursor).await?;
            return Ok(BooruPage { items, next });
        }
        let mut cur: MergedCursor = cursor.as_deref().and_then(|c| serde_json::from_str(c).ok()).unwrap_or_default();
        let boorus: Vec<Booru> = settings.active().into_iter().filter(|b| !matches!(cur.0.get(b.key()), Some(None))).collect();
        let asks = boorus.iter().map(|&b| {
            let at = cur.0.get(b.key()).cloned().flatten();
            let f = one(b, at);
            async move { (b, f.await) }
        });
        let mut pages = Vec::new();
        let mut waiting = false;
        let mut error = None;
        for (b, r) in futures_util::future::join_all(asks).await {
            match r {
                Ok((items, next)) => {
                    cur.0.insert(b.key().to_string(), next);
                    pages.push(items);
                }
                Err(e) => {
                    log::warn!("{}: booru browse: {e}", b.host());
                    waiting = true;
                    error.get_or_insert(e);
                }
            }
        }
        if pages.is_empty() && mode != BrowseCache::Normal {
            if let Some(e) = error { return Err(e); }
        }
        let more = cur.0.values().any(|v| v.is_some()) || (waiting && !pages.is_empty());
        Ok(BooruPage {
            items: merge_pages(pages),
            next: more.then(|| serde_json::to_string(&cur).unwrap_or_default()),
        })
    }

    /// Queue booru posts found by browsing. Each goes under the creator
    /// whose saved booru search is one of its tags (My creators), or else
    /// under the search itself (service "booru").
    pub fn queue_booru_browse(&self, search: &str, posts: &[BooruPost]) -> Result<BooruQueued> {
        let mut groups: Vec<((crate::sites::SiteId, String, String, String), Vec<BooruPost>)> = Vec::new();
        {
            // Every saved search of these boorus, read once (looking each
            // tag up read the table once per tag).
            let mut owners: HashMap<(String, String), (crate::sites::SiteId, String, String, String)> = HashMap::new();
            {
                let conn = self.db.conn()?;
                let mut st = conn.prepare_cached(
                    "SELECT bc.booru, lower(bc.search), c.site, c.service, c.id, COALESCE(NULLIF(c.display_name, ''), c.name)
                     FROM booru_creators bc CROSS JOIN creators c ON c.service = bc.service AND c.id = bc.creator_id
                     WHERE bc.search IS NOT NULL AND bc.search != ''
                     ORDER BY c.rowid",
                )?;
                let rows = st.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                })?;
                for (booru, search, site, sv, id, name) in rows.flatten() {
                    if let Ok(site) = crate::sites::SiteId::parse(&site) {
                        // The first (oldest) creator wins, as before.
                        owners.entry((booru, search)).or_insert((site, sv, id, name));
                    }
                }
            }
            for p in posts {
                let owner = p.tags.iter().find_map(|t| {
                    let t = t.to_ascii_lowercase();
                    let bare = t.split_once(':').map(|(_, x)| x.to_string()).unwrap_or_else(|| t.clone());
                    [t, bare].into_iter().find_map(|k| owners.get(&(p.booru.key().to_string(), k)).cloned())
                });
                let key = owner.unwrap_or_else(|| {
                    (crate::sites::SiteId::Kemono, "booru".to_string(), search.trim().to_string(), search.trim().to_string())
                });
                match groups.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, v)) => v.push(p.clone()),
                    None => groups.push((key, vec![p.clone()])),
                }
            }
        }
        let mut out = BooruQueued::default();
        for ((site, service, id, name), ps) in groups {
            let r = self.queue_booru_posts(site, &service, &id, &name, &ps, 1, false)?;
            out.queued += r.queued;
            out.had += r.had;
            out.blocked += r.blocked;
            out.tag_blocked += r.tag_blocked;
            out.no_file += r.no_file;
        }
        Ok(out)
    }

    /// A page of the creator's posts on all of their boorus at once: a page
    /// from each booru (asked side by side), merged, each file once. A booru
    /// that fails or is resting is left out of this page and asked again
    /// with the next one.
    pub async fn booru_creator_merged(&self, service: &str, creator_id: &str, cursor: Option<String>) -> Result<BooruPage> {
        let mut cur: MergedCursor = cursor.as_deref().and_then(|c| serde_json::from_str(c).ok()).unwrap_or_default();
        let mut boorus: Vec<Booru> = self
            .creator_booru_rows(service, creator_id)?
            .into_iter()
            .filter(|(_, r)| r.search.is_some() && r.count != Some(0))
            .map(|(b, _)| b)
            .filter(|b| !matches!(cur.0.get(b.key()), Some(None)))
            .collect();
        boorus.sort_by_key(|b| b.key());
        let asks = boorus.iter().map(|&b| {
            let at = cur.0.get(b.key()).cloned().flatten();
            async move { (b, self.booru_creator_posts(service, creator_id, b, at).await) }
        });
        let mut pages = Vec::new();
        let mut waiting = false;
        for (b, r) in futures_util::future::join_all(asks).await {
            match r {
                Ok(page) => {
                    cur.0.insert(b.key().to_string(), page.next);
                    pages.push(page.items);
                }
                Err(e) => {
                    log::warn!("{}: merged booru listing: {e}", b.host());
                    waiting = true;
                }
            }
        }
        let more = cur.0.values().any(|v| v.is_some()) || (waiting && !pages.is_empty());
        Ok(BooruPage {
            items: merge_pages(pages),
            next: more.then(|| serde_json::to_string(&cur).unwrap_or_default()),
        })
    }
}

// ---- The booru post index -------------------------------------------------

/// Keep a booru post: its tags, links and file, keyed by the booru's post id
/// and found by the file's MD5 (the booru's) or SHA-256 (once a copy is
/// downloaded or matched). A post known only from Hydrus keeps the tags
/// read from the booru.
pub(crate) fn save_post(conn: &r2d2_sqlite::rusqlite::Connection, p: &BooruPost, sha256: Option<&str>) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO booru_posts (booru, post_id, md5, url, tags, sources, file_url, width, height, via_hydrus, fetched_at,
                                  sha256, hidden, preview_url, sample_url)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
         ON CONFLICT(booru, post_id) DO UPDATE SET
           md5 = COALESCE(excluded.md5, md5), url = excluded.url,
           -- Reuse packed tags if the new ordered list is identical. Resetting
           -- and repacking them caused dictionary counter churn and falsely
           -- marked entire export ranges dirty on ordinary refreshes.
           (tags, tags_ids) = (
             SELECT CASE WHEN keep THEN booru_posts.tags ELSE excluded.tags END,
                    CASE WHEN keep THEN booru_posts.tags_ids ELSE NULL END
             FROM (SELECT CASE WHEN excluded.via_hydrus THEN 1
                       WHEN booru_posts.tags_ids IS NULL OR NOT json_valid(booru_posts.tags_ids, 8) THEN 0
                       ELSE json_array_length(booru_posts.tags_ids) = json_array_length(excluded.tags)
                       AND (SELECT tags FROM booru_post_tags_read t
                            WHERE t.booru=booru_posts.booru AND t.post_id=booru_posts.post_id) = excluded.tags
                    END AS keep)
           ),
           sources = CASE WHEN excluded.via_hydrus THEN sources ELSE excluded.sources END,
           file_url = CASE WHEN excluded.via_hydrus THEN file_url
                           WHEN typeof(booru_posts.file_url)='blob'
                            AND COALESCE(excluded.md5, booru_posts.md5) IS booru_posts.md5
                            AND excluded.file_url IS (SELECT file_url FROM booru_posts_read p
                                                       WHERE p.rowid=booru_posts.rowid)
                           THEN booru_posts.file_url ELSE excluded.file_url END,
           width = COALESCE(excluded.width, width), height = COALESCE(excluded.height, height),
           via_hydrus = via_hydrus AND excluded.via_hydrus, fetched_at = excluded.fetched_at,
           sha256 = COALESCE(excluded.sha256, sha256),
           hidden = CASE WHEN excluded.via_hydrus THEN hidden ELSE excluded.hidden END,
           preview_url = COALESCE(excluded.preview_url, preview_url),
           sample_url = COALESCE(excluded.sample_url, sample_url)",
    )?
    .execute(params![
        p.booru.key(),
        p.id,
        p.md5.as_ref().map(|m| m.to_ascii_lowercase()),
        p.url,
        serde_json::to_string(&p.tags)?,
        serde_json::to_string(&p.sources)?,
        p.file_url,
        p.width,
        p.height,
        p.via_hydrus,
        now(),
        sha256.map(|x| x.to_ascii_lowercase()),
        p.hidden,
        p.preview_url,
        p.sample_url,
    ])?;
    Ok(())
}

/// Keep a page of a creator's booru search and note the posts as theirs.
/// Returns the ids not noted before.
fn index_posts(conn: &mut crate::db::Conn, service: &str, creator_id: &str, b: Booru, posts: &[BooruPost]) -> Result<Vec<String>> {
    if posts.is_empty() {
        return Ok(Vec::new());
    }
    let tx = conn.transaction()?;
    let mut link = tx.prepare_cached(
        "INSERT OR IGNORE INTO booru_creator_posts (service, creator_id, booru, post_id, seen_at) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let mut new = Vec::new();
    for p in posts {
        save_post(&tx, p, None)?;
        if link.execute(params![service, creator_id, b.key(), p.id, now()])? > 0 {
            new.push(p.id.clone());
        }
    }
    drop(link);
    tx.commit()?;
    Ok(new)
}

/// A downloaded post of one of the sites (not a booru's) with the same file.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SitePostRef {
    pub site: crate::sites::SiteId,
    pub service: String,
    pub creator_id: String,
    pub post_id: String,
    pub title: Option<String>,
}

/// The site post whose downloaded file is this one (by MD5 or SHA-256).
fn site_post_for(conn: &crate::db::Conn, md5: Option<&str>, sha256: Option<&str>) -> Option<SitePostRef> {
    // By MD5, else by SHA-256: one indexed lookup each (an OR of the two
    // read the whole table, once per listed post).
    let by = |column: &str, hash: &str| -> Option<SitePostRef> {
        let mut st = conn
            .prepare_cached(&format!(
                "SELECT l.site, l.service, l.creator_id, l.post_id,
                        COALESCE(NULLIF(p.title, ''), (SELECT d.post_title FROM downloads d WHERE d.dest = l.dest AND d.post_id = l.post_id LIMIT 1))
                 FROM library_files l
                 LEFT JOIN posts p ON p.site = l.site AND p.service = l.service AND p.creator_id = l.creator_id AND p.id = l.post_id
                 WHERE l.{column} = ?1 AND l.missing_at IS NULL AND l.post_id NOT LIKE 'booru-%'
                 ORDER BY l.id LIMIT 1"
            ))
            .ok()?;
        let (site, service, creator_id, post_id, title) = st
            .query_row([hash.to_ascii_lowercase()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            })
            .ok()?;
        Some(SitePostRef { site: crate::sites::SiteId::parse(&site).ok()?, service, creator_id, post_id, title })
    };
    md5.and_then(|m| by("md5", m)).or_else(|| sha256.and_then(|h| by("sha256", h)))
}

/// The booru posts with a file, by its MD5 or SHA-256: tags from every
/// booru that has it.
pub(crate) fn posts_by_hash(conn: &r2d2_sqlite::rusqlite::Connection, md5: Option<&str>, sha256: Option<&str>) -> Result<Vec<BooruPost>> {
    let md5 = md5.map(|m| m.to_ascii_lowercase());
    let sha = sha256.map(|m| m.to_ascii_lowercase());
    let mut posts: Vec<BooruPost> = Vec::new();
    if md5.is_none() && sha.is_none() {
        return Ok(posts);
    }
    let mut st = conn.prepare_cached(
        "SELECT booru, post_id, url,
           (SELECT tags FROM booru_post_tags_read t WHERE t.booru = p.booru AND t.post_id = p.post_id),
           sources, file_url, width, height, via_hydrus, hidden, preview_url, sample_url, md5
         FROM booru_posts_read p WHERE (?1 IS NOT NULL AND md5 = ?1) OR (?2 IS NOT NULL AND sha256 = ?2)",
    )?;
    let rows = st.query_map(params![md5, sha], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<i64>>(6)?,
            r.get::<_, Option<i64>>(7)?,
            r.get::<_, Option<bool>>(8)?,
            r.get::<_, Option<String>>(9)?,
            r.get::<_, Option<String>>(10)?,
            r.get::<_, Option<String>>(11)?,
            r.get::<_, Option<String>>(12)?,
        ))
    })?;
    for row in rows.flatten() {
        let Some(b) = Booru::parse(&row.0) else { continue };
        if posts.iter().any(|p| p.booru == b && p.id == row.1) {
            continue;
        }
        let id = row.1;
        posts.push(BooruPost {
            page_file: false,
            booru: b,
            url: row.2.unwrap_or_else(|| b.post_url(&id)),
            id,
            md5: row.12,
            tags: row.3.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default(),
            sources: row.4.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default(),
            file_url: row.5,
            width: row.6,
            height: row.7,
            via_hydrus: row.8.unwrap_or(false),
            hidden: row.9,
            created: None,
            preview_url: row.10,
            sample_url: row.11,
            file_type: None,
        });
    }
    posts.sort_by_key(|p| Booru::all().iter().position(|b| *b == p.booru));
    Ok(posts)
}

/// A booru download as the Downloaded page shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BooruCard {
    pub booru: Booru,
    pub post_id: String,
    /// The post's page on the booru.
    pub url: String,
    /// The downloaded file (its thumbnail and the file itself).
    pub library_id: Option<i64>,
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_post: Option<SitePostRef>,
}

/// The booru download behind a library post id ("booru-<booru>-<id>"), with
/// the title and tags to show: a site post with the same file lends its
/// title.
pub fn booru_card(
    conn: &crate::db::Conn,
    site: crate::sites::SiteId,
    service: &str,
    creator_id: &str,
    post_id: &str,
) -> Option<(BooruCard, String, Vec<String>)> {
    let (b, id) = parse_queue_post_id(post_id)?;
    let file: Option<(i64, String, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT id, name, md5, sha256, dest FROM library_files
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4 AND missing_at IS NULL
             ORDER BY id LIMIT 1",
            params![site.as_str(), service, creator_id, post_id],
            |r| {
                let name: String = r.get(1)?;
                let dest: String = r.get(4)?;
                let name = resolved_saved_name(post_id, &name, &dest).unwrap_or(name);
                Ok((r.get(0)?, name, r.get(2)?, r.get(3)?))
            },
        )
        .optional()
        .ok()
        .flatten();
    let indexed: Option<(Option<String>, Option<String>, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT url, (SELECT tags FROM booru_post_tags_read t WHERE t.booru = p.booru AND t.post_id = p.post_id),
                    md5, sha256 FROM booru_posts_read p WHERE booru = ?1 AND post_id = ?2",
            params![b.key(), id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .ok()
        .flatten();
    let md5 = file.as_ref().and_then(|f| f.2.clone()).or_else(|| indexed.as_ref().and_then(|i| i.2.clone()));
    let sha = file.as_ref().and_then(|f| f.3.clone()).or_else(|| indexed.as_ref().and_then(|i| i.3.clone()));
    let site_post = site_post_for(conn, md5.as_deref(), sha.as_deref());
    let tags: Vec<String> = indexed
        .as_ref()
        .and_then(|i| i.1.as_deref())
        .and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or_default();
    let title = site_post
        .as_ref()
        .and_then(|s| s.title.clone())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| format!("{} #{id}", b.label()));
    Some((
        BooruCard {
            booru: b,
            url: indexed.and_then(|i| i.0).unwrap_or_else(|| b.post_url(&id)),
            post_id: id,
            library_id: file.as_ref().map(|f| f.0),
            name: file.map(|f| f.1),
            site_post,
        },
        title,
        tags,
    ))
}

fn md5_of_post(p: &BooruPost) -> Option<String> {
    p.md5.as_ref().map(|m| m.to_ascii_lowercase())
}

/// Booru posts as listed: downloaded, queued, blacklisted (by file or tag),
/// and the site post with the same file.
fn list_posts(conn: &crate::db::Conn, posts: Vec<BooruPost>, tags: &TagBlacklist) -> Result<Vec<BooruListed>> {
    let mut have = conn.prepare_cached(
        "SELECT id FROM library_files WHERE md5 = ?1 AND missing_at IS NULL AND extracted_to IS NULL
         ORDER BY id LIMIT 1",
    )?;
    // Boorus that give no MD5 (rule34.xyz): its own download, by post.
    let mut by_post = conn.prepare_cached(
        "SELECT id FROM library_files WHERE post_id = ?1 AND missing_at IS NULL AND extracted_to IS NULL ORDER BY id LIMIT 1",
    )?;
    let mut queued = conn.prepare_cached("SELECT 1 FROM downloads WHERE post_id = ?1 AND status != 'done' LIMIT 1")?;
    let mut blocked = conn.prepare_cached("SELECT 1 FROM booru_blocked WHERE (booru = ?1 AND post_id = ?2) OR (?3 IS NOT NULL AND md5 = ?3)
             UNION ALL SELECT 1 FROM blocked_files WHERE ?3 IS NOT NULL AND md5 = ?3 COLLATE NOCASE LIMIT 1")?;
    Ok(posts
        .into_iter()
        .map(|p| {
            let library_id: Option<i64> = p
                .md5
                .as_ref()
                .and_then(|m| have.query_row([m.to_ascii_lowercase()], |r| r.get(0)).ok())
                .or_else(|| by_post.query_row([queue_post_id(&p)], |r| r.get(0)).ok());
            BooruListed {
                downloaded: library_id.is_some(),
                library_id,
                queued: queued.exists([queue_post_id(&p)]).unwrap_or(false),
                blocked: blocked.exists(params![p.booru.key(), p.id, md5_of_post(&p)]).unwrap_or(false),
                site_post: site_post_for(conn, p.md5.as_deref(), None),
                tag_blocked: tags.hit_file(conn, &p),
                also: Vec::new(),
                post: p,
            }
        })
        .collect())
}

/// One listed post's download state, read again from the database alone
/// (the cards follow downloads as they finish without asking the booru).
#[derive(Debug, Clone, Deserialize)]
pub struct BooruStateAsk {
    pub booru: String,
    pub id: String,
    pub md5: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BooruState {
    pub booru: String,
    pub id: String,
    pub downloaded: bool,
    pub library_id: Option<i64>,
    pub queued: bool,
}

/// A mirror-site creator whose artist tag on a booru is known
/// (booru_creators), so booru tags can point at the creator.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagCreator {
    pub booru: String,
    /// The booru search, lowercase (an artist tag).
    pub search: String,
    pub site: String,
    pub service: String,
    pub creator_id: String,
    pub name: String,
    pub followed: bool,
}

/// Every creator with a known booru search; a followed creator wins a tag
/// shared by several, else the oldest.
pub fn tag_creators(conn: &crate::db::Conn) -> Result<Vec<TagCreator>> {
    let mut st = conn.prepare(
        "SELECT booru, search, COALESCE(fsite, csite), service, creator_id,
                COALESCE(cname, fname, creator_id), fsite IS NOT NULL
         FROM (SELECT bc.booru, lower(bc.search) AS search, bc.service, bc.creator_id,
                 (SELECT site FROM subscriptions s WHERE s.service = bc.service AND s.creator_id = bc.creator_id LIMIT 1) AS fsite,
                 (SELECT name FROM subscriptions s WHERE s.service = bc.service AND s.creator_id = bc.creator_id LIMIT 1) AS fname,
                 c.site AS csite, COALESCE(NULLIF(c.display_name, ''), c.name) AS cname, c.rowid AS crow
               FROM booru_creators bc
               LEFT JOIN creators c ON c.rowid = (SELECT rowid FROM creators WHERE service = bc.service AND id = bc.creator_id ORDER BY rowid LIMIT 1)
               WHERE bc.search IS NOT NULL AND bc.search != '')
         ORDER BY fsite IS NULL, crow",
    )?;
    let rows = st.query_map([], |r| {
        Ok(TagCreator {
            booru: r.get(0)?,
            search: r.get(1)?,
            site: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            service: r.get(3)?,
            creator_id: r.get(4)?,
            name: r.get(5)?,
            followed: r.get(6)?,
        })
    })?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for t in rows.flatten() {
        if !t.site.is_empty() && seen.insert((t.booru.clone(), t.search.clone())) {
            out.push(t);
        }
    }
    Ok(out)
}

pub fn booru_states(conn: &crate::db::Conn, asks: &[BooruStateAsk]) -> Result<Vec<BooruState>> {
    let mut by_md5 = conn.prepare_cached(
        "SELECT id FROM library_files WHERE md5 = ?1 AND missing_at IS NULL AND extracted_to IS NULL
         ORDER BY id LIMIT 1",
    )?;
    let mut by_post = conn.prepare_cached(
        "SELECT id FROM library_files WHERE post_id = ?1 AND missing_at IS NULL AND extracted_to IS NULL ORDER BY id LIMIT 1",
    )?;
    let mut queued = conn.prepare_cached("SELECT 1 FROM downloads WHERE post_id = ?1 AND status != 'done' LIMIT 1")?;
    let mut out = Vec::with_capacity(asks.len());
    for a in asks {
        let qid = format!("booru-{}-{}", a.booru, a.id);
        let library_id: Option<i64> = a
            .md5
            .as_ref()
            .and_then(|m| by_md5.query_row([m.to_ascii_lowercase()], |r| r.get(0)).ok())
            .or_else(|| by_post.query_row([&qid], |r| r.get(0)).ok());
        out.push(BooruState {
            booru: a.booru.clone(),
            id: a.id.clone(),
            downloaded: library_id.is_some(),
            library_id,
            queued: queued.exists([&qid]).unwrap_or(false),
        });
    }
    Ok(out)
}

/// A booru download's queue post id → (booru, post id).
pub fn parse_queue_post_id(post_id: &str) -> Option<(Booru, String)> {
    let (key, id) = post_id.strip_prefix("booru-")?.rsplit_once('-')?;
    Some((Booru::parse(key)?, id.to_string()))
}

/// The shared folder of booru files, under the download folder.
pub fn booru_root(download_root: &str) -> std::path::PathBuf {
    std::path::Path::new(download_root).join("Boorus")
}

/// Where a downloaded booru file is kept: by its SHA-256, Hydrus style
/// (`Boorus/f<first two>/<sha256>.<ext>`), so one file is kept once
/// whichever booru posts and creators have it.
pub fn booru_file_path(download_root: &str, sha256: &str, ext: &str) -> std::path::PathBuf {
    let sha = sha256.to_ascii_lowercase();
    booru_root(download_root).join(format!("f{}", &sha[..2])).join(format!("{sha}.{ext}"))
}

/// Whether a queued post id is a booru post's.
pub fn is_booru_post(post_id: &str) -> bool {
    post_id.starts_with("booru-")
}

/// A known-copy hit can link a queued "<id>.bin" to already saved media
/// without resolving the Booru page. Preserve the post name, using the
/// existing local media extension instead of its placeholder.
pub(crate) fn resolved_saved_name(post_id: &str, name: &str, dest: &str) -> Option<String> {
    let (_, id) = post_id.strip_prefix("booru-")?.rsplit_once('-')?;
    let (stem, ext) = name.rsplit_once('.')?;
    if stem != id || !ext.eq_ignore_ascii_case("bin") {
        return None;
    }
    let ext = std::path::Path::new(dest).extension()?.to_str()?;
    if ext.is_empty() || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) || ext.eq_ignore_ascii_case("bin") {
        return None;
    }
    Some(format!("{stem}.{}", ext.to_ascii_lowercase()))
}

/// The download queue's post id for a booru post's file.
fn queue_post_id(p: &BooruPost) -> String {
    format!("booru-{}-{}", p.booru.key(), p.id)
}

/// What queueing booru posts did.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BooruQueued {
    pub queued: usize,
    /// Already downloaded, or already in the queue.
    pub had: usize,
    pub blocked: usize,
    /// Left out for a blacklisted tag.
    pub tag_blocked: usize,
    /// No original file to get (hidden without an account, or removed).
    pub no_file: usize,
}

/// Tags that keep booru posts from downloading: the global ones and a
/// creator's own. A tag matches with or without its namespace
/// (`character:x` and `x`), ignoring case and spaces vs underscores.
#[derive(Debug, Default, Clone)]
pub struct TagBlacklist(HashSet<String>, HashMap<Booru, HashSet<String>>);

fn norm_tag(t: &str) -> String {
    t.trim().to_lowercase().replace(' ', "_")
}

impl TagBlacklist {
    pub fn new<'a>(tags: impl IntoIterator<Item = &'a String>) -> Self {
        TagBlacklist(tags.into_iter().map(|t| norm_tag(t)).filter(|t| !t.is_empty()).collect(), HashMap::new())
    }

    /// Each booru's own blacklisted tags (for its posts only).
    pub fn with_boorus(mut self, settings: &BooruSettings) -> Self {
        for (key, a) in &settings.sites {
            let set: HashSet<String> = a.blocked_tags.iter().map(|t| norm_tag(t)).filter(|t| !t.is_empty()).collect();
            if let (false, Some(b)) = (set.is_empty(), Booru::parse(key)) {
                self.1.insert(b, set);
            }
        }
        self
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty() && self.1.is_empty()
    }

    /// The first blacklisted tag the file has: on this post, or on any
    /// booru post with the same file (by MD5).
    pub fn hit_file(&self, conn: &r2d2_sqlite::rusqlite::Connection, p: &BooruPost) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        self.hit(p).or_else(|| {
            posts_by_hash(conn, p.md5.as_deref(), None)
                .ok()?
                .iter()
                .filter(|o| !(o.booru == p.booru && o.id == p.id))
                // This booru's own tags, also on the other copies' tags.
                .find_map(|o| self.hit_on(o, p.booru))
        })
    }

    /// The first blacklisted tag the post has.
    pub fn hit(&self, p: &BooruPost) -> Option<String> {
        self.hit_on(p, p.booru)
    }

    /// The first blacklisted tag the post has, for a file on booru `on`
    /// (its own blacklist counts with the global one).
    fn hit_on(&self, p: &BooruPost, on: Booru) -> Option<String> {
        let own = self.1.get(&on);
        if self.0.is_empty() && own.is_none() {
            return None;
        }
        let has = |t: &String| self.0.contains(t) || own.is_some_and(|o| o.contains(t));
        p.tags.iter().find_map(|t| {
            let n = norm_tag(t);
            let bare = n.split_once(':').map(|(_, b)| b.to_string());
            (has(&n) || bare.as_ref().is_some_and(|b| has(b))).then(|| t.clone())
        })
    }
}

impl Core {
    /// The creator's own blacklisted booru tags.
    pub fn creator_blocked_tags(&self, service: &str, creator_id: &str) -> Result<Vec<String>> {
        let tags: Option<String> = self
            .db
            .conn()?
            .query_row(
                "SELECT tags FROM booru_blocked_tags WHERE service = ?1 AND creator_id = ?2",
                params![service, creator_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(tags.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default())
    }

    pub fn set_creator_blocked_tags(&self, service: &str, creator_id: &str, tags: Vec<String>) -> Result<()> {
        let mut tags: Vec<String> = tags.iter().map(|t| norm_tag(t)).filter(|t| !t.is_empty()).collect();
        tags.sort();
        tags.dedup();
        let conn = self.db.conn()?;
        if tags.is_empty() {
            conn.execute(
                "DELETE FROM booru_blocked_tags WHERE service = ?1 AND creator_id = ?2",
                params![service, creator_id],
            )?;
        } else {
            conn.execute(
                "INSERT INTO booru_blocked_tags (service, creator_id, tags) VALUES (?1, ?2, ?3)
                 ON CONFLICT(service, creator_id) DO UPDATE SET tags = excluded.tags",
                params![service, creator_id, serde_json::to_string(&tags)?],
            )?;
        }
        Ok(())
    }

    /// The global blacklisted tags and the creator's.
    pub fn tag_blacklist(&self, service: &str, creator_id: &str) -> TagBlacklist {
        let mine = self.creator_blocked_tags(service, creator_id).unwrap_or_default();
        let settings = self.settings().boorus;
        TagBlacklist::new(settings.blocked_tags.iter().chain(mine.iter())).with_boorus(&settings)
    }

    /// Put or take a booru post on the blacklist.
    /// The file is blocked by its MD5 (from the index), so the same file is
    /// blocked on every booru; unblocking it anywhere unblocks it everywhere.
    pub fn set_booru_blocked(&self, b: Booru, post_id: &str, blocked: bool) -> Result<()> {
        let conn = self.db.conn()?;
        let md5: Option<String> = conn
            .query_row(
                "SELECT md5 FROM booru_posts WHERE booru = ?1 AND post_id = ?2",
                params![b.key(), post_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if blocked {
            conn.execute(
                "INSERT INTO booru_blocked (booru, post_id, blocked_at, md5) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(booru, post_id) DO UPDATE SET md5 = COALESCE(excluded.md5, md5)",
                params![b.key(), post_id, now(), md5],
            )?;
            // The same file on the sites: blocked by its SHA-256 when known
            // (from the index, or a downloaded copy).
            let sha: Option<String> = conn
                .query_row(
                    "SELECT sha256 FROM booru_posts WHERE booru = ?1 AND post_id = ?2 AND sha256 IS NOT NULL
                     UNION ALL SELECT lower(sha256) FROM library_files
                       WHERE ?3 IS NOT NULL AND md5 = ?3 COLLATE NOCASE AND sha256 IS NOT NULL LIMIT 1",
                    params![b.key(), post_id, md5],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(h) = sha {
                conn.execute(
                    "INSERT OR IGNORE INTO blocked_files (sha256, name, url, source, added_at, md5)
                     VALUES (?1, ?2, ?3, 'booru', ?4, ?5)",
                    params![h.to_ascii_lowercase(), format!("{} #{post_id}", b.label()), format!("booru:{}:{post_id}", b.key()), now(), md5],
                )?;
            }
            // Waiting in the queue (from any booru): taken out.
            conn.execute(
                "DELETE FROM downloads WHERE status IN ('queued', 'failed', 'paused')
                   AND (post_id = ?1 OR (?2 IS NOT NULL AND post_id LIKE 'booru-%' AND md5 = ?2))",
                params![format!("booru-{}-{}", b.key(), post_id), md5],
            )?;
            let _ = tauri::Emitter::emit(&self.app, "downloads-changed", ());
        } else {
            conn.execute(
                "DELETE FROM booru_blocked WHERE (booru = ?1 AND post_id = ?2) OR (?3 IS NOT NULL AND md5 = ?3)",
                params![b.key(), post_id, md5],
            )?;
            // Unblocked anywhere is unblocked everywhere.
            conn.execute(
                "DELETE FROM blocked_files WHERE ?1 IS NOT NULL AND md5 = ?1 COLLATE NOCASE",
                params![md5],
            )?;
        }
        Ok(())
    }

    /// Queue the original files of booru posts for a creator, checked
    /// against the booru's MD5 (so never a smaller copy). They download to
    /// `Boorus/incoming/` and are then kept in the shared booru folder by
    /// SHA-256 (see `booru_file_path`), unless the library already has the
    /// same file. Downloaded, queued and blacklisted posts are left out.
    pub fn queue_booru_posts(
        &self,
        site: crate::sites::SiteId,
        service: &str,
        creator_id: &str,
        creator_name: &str,
        posts: &[BooruPost],
        priority: i64,
        from_follow: bool,
    ) -> Result<BooruQueued> {
        let mut s = self.settings();
        s.download_root = crate::storage::absolute_root(&self.dirs, &s.download_root)
            .to_string_lossy()
            .into_owned();
        let dir = booru_root(&s.download_root).join("incoming");
        let tags = self.tag_blacklist(service, creator_id);
        let mut out = BooruQueued::default();
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        {
            // This booru post's file is downloaded already. (The same file
            // under another post is queued all the same: the download sees
            // it's there and links it without fetching it.)
            let mut have = tx.prepare_cached(
                "SELECT 1 FROM library_files WHERE post_id = ?1 AND missing_at IS NULL LIMIT 1",
            )?;
            let mut blocked = tx.prepare_cached("SELECT 1 FROM booru_blocked WHERE (booru = ?1 AND post_id = ?2) OR (?3 IS NOT NULL AND md5 = ?3)
             UNION ALL SELECT 1 FROM blocked_files WHERE ?3 IS NOT NULL AND md5 = ?3 COLLATE NOCASE LIMIT 1")?;
            let mut insert = tx.prepare_cached(
                "INSERT OR IGNORE INTO downloads
                   (site, service, creator_id, creator_name, post_id, post_title, url, dest, name, md5,
                    status, priority, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'queued', ?11, ?12, ?12)",
            )?;
            let mut requeue = tx.prepare_cached(
                "UPDATE downloads SET status = 'queued', attempts = 0, next_attempt_at = 0, error = NULL,
                   priority = MAX(priority, ?2), updated_at = ?3
                 WHERE dest = ?1 AND status IN ('failed', 'paused')",
            )?;
            let mut dismissed = tx.prepare_cached("SELECT 1 FROM booru_follow_dismissed WHERE queue_post_id = ?1")?;
            let mut undismiss = tx.prepare_cached("DELETE FROM booru_follow_dismissed WHERE queue_post_id = ?1")?;
            for p in posts {
                let queue_id = queue_post_id(p);
                if from_follow && dismissed.exists([&queue_id])? {
                    // This was an explicit removal, not a block or a failed fetch.
                    out.had += 1;
                    continue;
                }
                if blocked.exists(params![p.booru.key(), p.id, md5_of_post(p)])? {
                    out.blocked += 1;
                    continue;
                }
                if tags.hit_file(&tx, p).is_some() {
                    out.tag_blocked += 1;
                    continue;
                }
                // Shared metadata and some listings omit the direct file URL.
                // Queue the canonical post URL; the worker resolves it on demand.
                let page = (p.file_url.is_none() && p.hidden.is_none() && p.booru.valid_post_id(&p.id))
                    .then(|| p.booru.post_url(&p.id));
                let Some(url) = p.file_url.as_deref().filter(|u| u.starts_with("http")).or(page.as_deref()) else {
                    out.no_file += 1;
                    continue;
                };
                let md5 = p.md5.as_ref().map(|m| m.to_ascii_lowercase());
                if have.exists([&queue_id]).unwrap_or(false) {
                    out.had += 1;
                    continue;
                }
                let ext = url_ext(url).filter(|_| page.is_none()).unwrap_or_else(|| "bin".into());
                let name = format!("{}.{ext}", p.id);
                let dest = dir.join(format!("{}-{name}", p.booru.key()));
                let dest_s = dest.to_string_lossy().into_owned();
                let n = insert.execute(params![
                    site.as_str(),
                    service,
                    creator_id,
                    creator_name,
                    queue_id,
                    format!("{} #{}", p.booru.label(), p.id),
                    url,
                    dest_s,
                    name,
                    md5,
                    priority,
                    now(),
                ])?;
                // Follow checks leave existing paused/failed jobs alone. A manual
                // queue action still explicitly resumes or retries the file.
                if n > 0 || (!from_follow && requeue.execute(params![dest_s, priority, now()])? > 0) {
                    if !from_follow {
                        undismiss.execute([&queue_id])?;
                    }
                    out.queued += 1;
                } else {
                    out.had += 1;
                }
            }
        }
        tx.commit()?;
        if out.queued > 0 {
            let _ = tauri::Emitter::emit(&self.app, "downloads-changed", ());
            self.dl_wake.notify_one();
        }
        Ok(out)
    }

    /// Queue every post of the creator's search on a booru, a page at a
    /// time (paced like any other request to it).
    pub async fn queue_booru_creator(
        &self,
        site: crate::sites::SiteId,
        service: &str,
        creator_id: &str,
        creator_name: &str,
        b: Booru,
    ) -> Result<BooruQueued> {
        let total = self.walk_booru(site, service, creator_id, creator_name, b, Walk::QueueAll).await?;
        log::info!(
            "{}: queued {} of {creator_id}'s posts ({} had, {} blacklisted, {} without a file)",
            b.label(),
            total.queued,
            total.had,
            total.blocked,
            total.no_file
        );
        Ok(total)
    }

    /// Go through the creator's search on a booru, newest first, keeping
    /// the posts in the index and queueing what `how` says. A listing gone
    /// through to its end marks the creator's posts there as all known.
    async fn walk_booru(
        &self,
        site: crate::sites::SiteId,
        service: &str,
        creator_id: &str,
        creator_name: &str,
        b: Booru,
        how: Walk,
    ) -> Result<BooruQueued> {
        let Some(row) = self.creator_booru_rows(service, creator_id)?.remove(&b) else {
            return Ok(BooruQueued::default());
        };
        let Some(search) = row.search.clone() else {
            return Ok(BooruQueued::default());
        };
        let indexed = self.booru_indexed(service, creator_id, b)?;
        let acct = self.settings().boorus.account(b);
        let mut total = BooruQueued::default();
        let mut cursor: Option<String> = None;
        let mut ended = false;
        // A guard against a booru that never stops paging.
        for _ in 0..2_000 {
            if resting(b) {
                return Err(Error::other(format!(
                    "{} ({} queued so far)",
                    resting_text(b),
                    total.queued
                )));
            }
            let (posts, next) = search_posts(&self.http, b, &acct, &search, cursor.as_deref()).await?;
            let new = index_posts(&mut self.db.conn()?, service, creator_id, b, &posts)?;
            let take: Vec<BooruPost> = match how {
                Walk::QueueAll => posts.clone(),
                Walk::After(since) => posts.iter().filter(|p| post_num(p) > since).cloned().collect(),
            };
            if !take.is_empty() {
                let r = self.queue_booru_posts(site, service, creator_id, creator_name, &take, 0, matches!(how, Walk::After(_)))?;
                total.queued += r.queued;
                total.had += r.had;
                total.blocked += r.blocked;
                total.tag_blocked += r.tag_blocked;
                total.no_file += r.no_file;
            }
            // Known posts from here on: nothing more to find.
            let older = match how {
                Walk::After(since) => posts.iter().all(|p| post_num(p) <= since),
                _ => true,
            };
            if indexed && new.is_empty() && older && matches!(how, Walk::After(_)) {
                break;
            }
            match next {
                Some(n) if !posts.is_empty() => cursor = Some(n),
                _ => {
                    ended = true;
                    break;
                }
            }
        }
        if ended {
            self.db.conn()?.execute(
                "UPDATE booru_creators SET indexed_at = ?4 WHERE service = ?1 AND creator_id = ?2 AND booru = ?3",
                params![service, creator_id, b.key(), now()],
            )?;
        }
        Ok(total)
    }

    fn booru_indexed(&self, service: &str, creator_id: &str, b: Booru) -> Result<bool> {
        Ok(self
            .db
            .conn()?
            .query_row(
                "SELECT indexed_at FROM booru_creators WHERE service = ?1 AND creator_id = ?2 AND booru = ?3",
                params![service, creator_id, b.key()],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten()
            .is_some())
    }

    /// The newest post id of the creator's search on a booru (its first page).
    async fn newest_booru_post(&self, service: &str, creator_id: &str, b: Booru) -> Result<Option<i64>> {
        let Some(search) = self.creator_booru_rows(service, creator_id)?.remove(&b).and_then(|r| r.search) else {
            return Ok(None);
        };
        let (posts, _) = search_posts(&self.http, b, &self.settings().boorus.account(b), &search, None).await?;
        index_posts(&mut self.db.conn()?, service, creator_id, b, &posts)?;
        Ok(Some(posts.iter().map(post_num).max().unwrap_or(0)))
    }

    // ---- Booru follows ------------------------------------------------------

    /// Whether the creator's booru posts are followed, and how many of them
    /// are downloaded.
    pub fn booru_follow_info(&self, service: &str, creator_id: &str) -> Result<BooruFollowInfo> {
        let row: Option<(i64, i64)> = self
            .db
            .conn()?
            .query_row(
                "SELECT followed_at, checked_at FROM booru_follows WHERE service = ?1 AND creator_id = ?2",
                params![service, creator_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let rows = self.creator_booru_rows(service, creator_id)?;
        let progress = self.creator_booru_progress(service, creator_id)?;
        let mut info = BooruFollowInfo {
            followed: row.is_some(),
            followed_at: row.map(|r| r.0),
            checked_at: row.map(|r| r.1).filter(|c| *c > 0),
            boorus: 0,
            have: 0,
            downloadable: 0,
            indexed: true,
        };
        for (b, r) in rows {
            if r.search.is_none() {
                continue;
            }
            info.boorus += 1;
            let p = progress.get(&b).cloned().unwrap_or_default();
            info.have += p.have;
            if p.indexed {
                info.downloadable += p.downloadable;
            } else {
                info.indexed = false;
                info.downloadable += p.downloadable.max(r.count.unwrap_or(0));
            }
        }
        Ok(info)
    }

    /// Follow the creator's booru posts. With `backfill` the posts already
    /// there are queued too; otherwise only posts newer than now.
    pub async fn booru_follow(
        self: &Arc<Self>,
        site: crate::sites::SiteId,
        service: &str,
        creator_id: &str,
        creator_name: &str,
        backfill: bool,
    ) -> Result<()> {
        let mut since: BTreeMap<String, i64> = BTreeMap::new();
        if !backfill {
            for (b, r) in self.creator_booru_rows(service, creator_id)? {
                if r.search.is_none() || resting(b) {
                    continue;
                }
                match self.newest_booru_post(service, creator_id, b).await {
                    Ok(Some(n)) => {
                        since.insert(b.key().to_string(), n);
                    }
                    Ok(None) => {}
                    Err(e) => log::info!("booru follow: newest post on {}: {e}", b.host()),
                }
            }
        }
        self.db.conn()?.execute(
            "INSERT INTO booru_follows (service, creator_id, site, creator_name, followed_at, checked_at, since)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)
             ON CONFLICT(service, creator_id) DO UPDATE SET site = excluded.site, creator_name = excluded.creator_name,
               since = excluded.since, checked_at = 0",
            params![service, creator_id, site.as_str(), creator_name, now(), serde_json::to_string(&since)?],
        )?;
        let core = self.clone();
        let (service, creator_id) = (service.to_string(), creator_id.to_string());
        tauri::async_runtime::spawn(async move {
            if let Err(e) = core.sync_booru_follow(&service, &creator_id).await {
                log::warn!("booru follow {service}/{creator_id}: {e}");
            }
        });
        Ok(())
    }

    pub fn booru_unfollow(&self, service: &str, creator_id: &str) -> Result<()> {
        self.db.conn()?.execute(
            "DELETE FROM booru_follows WHERE service = ?1 AND creator_id = ?2",
            params![service, creator_id],
        )?;
        Ok(())
    }

    /// Check one followed creator's boorus: queue the posts newer than the
    /// follow (all of them on a backfill), and finish knowing the listing.
    pub async fn sync_booru_follow(&self, service: &str, creator_id: &str) -> Result<BooruQueued> {
        if self.http.network.is_paused() { return Err(Error::NetworkPaused); }
        let Some((site, name, since)) = self
            .db
            .conn()?
            .query_row(
                "SELECT site, creator_name, since FROM booru_follows WHERE service = ?1 AND creator_id = ?2",
                params![service, creator_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            )
            .optional()?
        else {
            return Ok(BooruQueued::default());
        };
        let site = crate::sites::SiteId::parse(&site)?;
        let mut since: BTreeMap<String, i64> = serde_json::from_str(&since).unwrap_or_default();
        let backfill = since.is_empty();
        let mut total = BooruQueued::default();
        let mut complete = true;
        let mut since_changed = false;
        for (b, r) in self.creator_booru_rows(service, creator_id)? {
            if self.http.network.is_paused() {
                complete = false;
                break;
            }
            if r.search.is_none() || !self.settings().boorus.active().contains(&b) {
                continue;
            }
            if resting(b) {
                complete = false;
                continue;
            }
            // A booru found after the follow (no starting point): its posts
            // so far count as old, unless the follow was a backfill.
            let how = match since.get(b.key()) {
                Some(n) => Walk::After(*n),
                None if backfill => Walk::After(0),
                None => match self.newest_booru_post(service, creator_id, b).await {
                    Ok(Some(n)) => {
                        since.insert(b.key().to_string(), n);
                        since_changed = true;
                        Walk::After(n)
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        log::info!("booru follow on {}: {e}", b.host());
                        complete = false;
                        continue;
                    }
                },
            };
            match self.walk_booru(site, service, creator_id, &name, b, how).await {
                Ok(q) => {
                    total.queued += q.queued;
                    total.had += q.had;
                    total.blocked += q.blocked;
                    total.tag_blocked += q.tag_blocked;
                    total.no_file += q.no_file;
                }
                Err(e) => {
                    log::info!("booru follow on {}: {e}", b.host());
                    complete = false;
                }
            }
        }
        let conn = self.db.conn()?;
        if since_changed && !backfill {
            conn.execute(
                "UPDATE booru_follows SET since = ?3 WHERE service = ?1 AND creator_id = ?2",
                params![service, creator_id, serde_json::to_string(&since)?],
            )?;
        }
        if complete {
            conn.execute(
                "UPDATE booru_follows SET checked_at = ?3 WHERE service = ?1 AND creator_id = ?2",
                params![service, creator_id, now()],
            )?;
        }
        if total.queued > 0 {
            log::info!("booru follow: queued {} new posts of {name}", total.queued);
        }
        Ok(total)
    }

    /// Check the followed creators' boorus that are due (as often as site
    /// follows are checked).
    pub async fn sync_booru_follows(&self, force: bool) {
        let hours = self.settings().check_interval_hours.max(1) as i64;
        let due: Vec<(String, String)> = match self.db.conn().and_then(|conn| {
            let mut st = conn.prepare("SELECT service, creator_id FROM booru_follows WHERE ?1 OR checked_at < ?2 ORDER BY checked_at")?;
            let rows = st
                .query_map(params![force, now() - hours * 3600], |r| Ok((r.get(0)?, r.get(1)?)))?
                .filter_map(|r| r.ok())
                .collect();
            Ok(rows)
        }) {
            Ok(d) => d,
            Err(e) => {
                log::warn!("booru follows: {e}");
                return;
            }
        };
        for (service, creator_id) in due {
            if let Err(e) = self.sync_booru_follow(&service, &creator_id).await {
                log::warn!("booru follow {service}/{creator_id}: {e}");
            }
        }
    }
}

/// How a walk through a creator's booru search treats its posts.
#[derive(Clone, Copy)]
enum Walk {
    QueueAll,
    /// Queue posts with a higher id than this.
    After(i64),
}

/// What orders a booru's posts, newest highest: the post id, or when the
/// booru's ids aren't numbers (Sankaku) the time it was posted.
fn post_num(p: &BooruPost) -> i64 {
    p.id.parse().ok().or(p.created).unwrap_or(0)
}

/// The Booru follow button's numbers.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BooruFollowInfo {
    pub followed: bool,
    pub followed_at: Option<i64>,
    pub checked_at: Option<i64>,
    /// Boorus with a search for the creator.
    pub boorus: usize,
    /// Downloaded and downloadable posts across them (not taken down).
    pub have: i64,
    pub downloadable: i64,
    /// Every listing has been gone through (the numbers are exact).
    pub indexed: bool,
}

/// What the boorus have of a post's files, per library file.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileBoorus {
    pub library_id: i64,
    pub url: String,
    pub md5: Option<String>,
    pub posts: Vec<BooruPost>,
    /// Boorus asked that don't have it.
    pub not_found: Vec<Booru>,
}

/// Overall numbers for Settings.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BooruStats {
    pub checked: i64,
    pub found: i64,
    pub per_booru: BTreeMap<String, (i64, i64)>,
    pub waiting: i64,
    pub resting: Vec<Booru>,
}

const MEDIA_EXTS: &[&str] = &["jpg", "jpeg", "png", "gif", "webp", "avif", "bmp", "mp4", "webm", "mkv", "mov", "m4v", "swf", "apng", "jxl"];

fn is_media(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, e)| MEDIA_EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

/// A library file to look up.
#[derive(Debug, Clone)]
struct Candidate {
    id: i64,
    dest: String,
    sha256: Option<String>,
    md5: Option<String>,
}

/// A booru's answer about a file is asked again after this long when it
/// had nothing (it may have been uploaded since).
const RECHECK_SECS: i64 = 60 * 86_400;
/// Hydrus is asked again for a file's booru links after a week (it's local
/// and cheap; its own downloaders may have added some).
const HYDRUS_RECHECK_SECS: i64 = 7 * 86_400;

impl Core {
    fn save_check(&self, md5: &str, b: Booru, found: Option<&str>, via: &str) -> Result<()> {
        self.db.conn()?.execute(
            "INSERT INTO booru_checks (md5, booru, checked_at, post_id, via) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(md5, booru) DO UPDATE SET checked_at = excluded.checked_at,
               post_id = excluded.post_id, via = excluded.via",
            params![md5, b.key(), now(), found, via],
        )?;
        Ok(())
    }

    /// Library files some active booru hasn't been asked about (or had
    /// nothing for a while ago), newest downloads first.
    fn booru_candidates(&self, active: &[Booru], limit: usize) -> Result<Vec<Candidate>> {
        if active.is_empty() {
            return Ok(Vec::new());
        }
        let keys: Vec<String> = active.iter().map(|b| format!("'{}'", b.key())).collect();
        let conn = self.db.conn()?;
        let sql = format!(
            "SELECT l.id, l.dest, l.name, l.sha256, l.md5 FROM library_files l
             WHERE l.missing_at IS NULL AND (l.md5 IS NULL OR (
               SELECT COUNT(*) FROM booru_checks c WHERE c.md5 = l.md5 AND c.booru IN ({k})
                 AND (c.post_id IS NOT NULL OR c.checked_at > ?1)) < {n})
             ORDER BY l.completed_at DESC LIMIT ?2",
            k = keys.join(","),
            n = active.len()
        );
        let mut st = conn.prepare(&sql)?;
        let rows = st
            .query_map(params![now() - RECHECK_SECS, (limit * 4) as i64], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?))
            })?
            .filter_map(|r| r.ok())
            .filter(|(_, _, name, _, _)| is_media(name))
            .take(limit)
            .map(|(id, dest, _, sha256, md5)| Candidate { id, dest, sha256, md5 })
            .collect();
        Ok(rows)
    }

    /// The MD5 of a library file: kept, else read from disk, else asked of
    /// Hydrus; kept for next time.
    async fn md5_of(&self, c: &Candidate) -> Option<String> {
        if let Some(m) = &c.md5 {
            return Some(m.to_ascii_lowercase());
        }
        let dest = c.dest.clone();
        let from_disk = tokio::task::spawn_blocking(move || -> Option<String> {
            use md5::Digest;
            use std::io::Read;
            let mut f = std::fs::File::open(&dest).ok()?;
            let mut h = md5::Md5::new();
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = f.read(&mut buf).ok()?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
            }
            Some(hex::encode(h.finalize()))
        })
        .await
        .ok()
        .flatten();
        let md5 = match from_disk {
            Some(m) => Some(m),
            None => {
                let sha = c.sha256.clone()?;
                let mut found = None;
                for client in self.settings().hydrus.clients.iter().filter(|c| c.enabled) {
                    let Ok(api) = crate::hydrus::Api::for_core(self, client) else { continue };
                    if let Ok(m) = api.md5_of(&sha).await {
                        found = m;
                        if found.is_some() {
                            break;
                        }
                    }
                }
                found
            }
        }?;
        if let Ok(conn) = self.db.conn() {
            let _ = conn.execute("UPDATE library_files SET md5 = ?2 WHERE id = ?1", params![c.id, md5]);
        }
        Some(md5)
    }

    /// The booru posts Hydrus already knows for files (by the URLs it has
    /// for them), per SHA-256.
    async fn boorus_in_hydrus(&self, sha256s: &[String]) -> HashMap<String, Vec<(Booru, String)>> {
        self.hydrus_booru_links(sha256s).await.unwrap_or_default()
    }

    /// The same, or None when no enabled client answered.
    async fn hydrus_booru_links(&self, sha256s: &[String]) -> Option<HashMap<String, Vec<(Booru, String)>>> {
        let mut out: HashMap<String, Vec<(Booru, String)>> = HashMap::new();
        if sha256s.is_empty() {
            return Some(out);
        }
        let mut answered = false;
        for client in self.settings().hydrus.clients.iter().filter(|c| c.enabled) {
            let Ok(api) = crate::hydrus::Api::for_core(self, client) else { continue };
            let Ok(urls) = api.known_urls(sha256s).await else { continue };
            answered = true;
            for (sha, list) in urls {
                let e = out.entry(sha).or_default();
                for u in list {
                    if let Some(found) = Booru::from_post_url(&u) {
                        if !e.contains(&found) {
                            e.push(found);
                        }
                    }
                }
            }
        }
        answered.then_some(out)
    }

    /// Keep the booru posts that Hydrus has links to for a file (no tags:
    /// those come from the booru if it's asked later).
    fn save_hydrus_posts(&self, known: &[(Booru, String)], md5: Option<&str>, sha256: Option<&str>) -> Result<usize> {
        for (b, id) in known {
            let p = BooruPost {
                page_file: false,
                booru: *b,
                url: b.post_url(id),
                id: id.clone(),
                md5: md5.map(str::to_string),
                tags: vec![],
                sources: vec![],
                file_url: None,
                width: None,
                height: None,
                via_hydrus: true,
                preview_url: None,
                sample_url: None,
                hidden: None,
                created: None,
                file_type: None,
            };
            save_post(&**self.db.conn()?, &p, sha256)?;
            if let Some(m) = md5 {
                self.save_check(m, *b, Some(id), "hydrus")?;
            }
        }
        Ok(known.len())
    }

    /// Ask Hydrus for the booru post links of library files it hasn't been
    /// asked about lately, and keep them (every booru StashDDL knows, on or
    /// not). Costs the boorus nothing. Returns (files asked, posts found),
    /// or None when no Hydrus client answered.
    pub(crate) async fn booru_hydrus_pass(self: &Arc<Self>, limit: usize) -> Result<Option<(usize, usize)>> {
        if !self.settings().hydrus.clients.iter().any(|c| c.enabled && self.hydrus.is_online(&c.id)) {
            return Ok(None);
        }
        let files: Vec<Candidate> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT l.id, l.dest, l.name, l.sha256, l.md5 FROM library_files l
                 LEFT JOIN booru_hydrus_checks h ON h.sha256 = l.sha256
                 WHERE l.sha256 IS NOT NULL AND (h.checked_at IS NULL OR h.checked_at < ?1)
                 GROUP BY l.sha256 ORDER BY l.completed_at DESC LIMIT ?2",
            )?;
            let rows = st
                .query_map(params![now() - HYDRUS_RECHECK_SECS, limit as i64], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?))
                })?
                .filter_map(|r| r.ok())
                .map(|(id, dest, name, sha256, md5)| (is_media(&name), Candidate { id, dest, sha256: Some(sha256.to_ascii_lowercase()), md5 }))
                .collect::<Vec<_>>();
            // Files that aren't images or videos are only marked as asked.
            for (_, c) in rows.iter().filter(|(m, _)| !m) {
                conn.execute(
                    "INSERT OR REPLACE INTO booru_hydrus_checks (sha256, checked_at) VALUES (?1, ?2)",
                    params![c.sha256, now()],
                )?;
            }
            rows.into_iter().filter(|(m, _)| *m).map(|(_, c)| c).collect()
        };
        if files.is_empty() {
            return Ok(Some((0, 0)));
        }
        let shas: Vec<String> = files.iter().filter_map(|c| c.sha256.clone()).collect();
        let Some(known) = self.hydrus_booru_links(&shas).await else {
            return Ok(None);
        };
        let mut found = 0;
        for c in &files {
            let sha = c.sha256.as_deref().unwrap_or_default();
            if let Some(list) = known.get(sha).filter(|l| !l.is_empty()) {
                let md5 = self.md5_of(c).await;
                found += self.save_hydrus_posts(list, md5.as_deref(), Some(sha))?;
            }
            self.db.conn()?.execute(
                "INSERT OR REPLACE INTO booru_hydrus_checks (sha256, checked_at) VALUES (?1, ?2)",
                params![sha, now()],
            )?;
        }
        Ok(Some((files.len(), found)))
    }

    /// Look files up on the active boorus. Returns how many booru posts
    /// were found.
    async fn booru_lookup(self: &Arc<Self>, files: Vec<Candidate>, active: &[Booru]) -> Result<usize> {
        let settings = self.settings().boorus;
        let shas: Vec<String> = files.iter().filter_map(|c| c.sha256.clone()).collect();
        let in_hydrus = self.boorus_in_hydrus(&shas).await;
        let mut found = 0;
        for c in files {
            let Some(md5) = self.md5_of(&c).await else {
                continue;
            };
            let known = c.sha256.as_ref().and_then(|s| in_hydrus.get(s)).cloned().unwrap_or_default();
            // Hydrus knows the booru posts already (any booru): no need to ask.
            found += self.save_hydrus_posts(&known, Some(&md5), c.sha256.as_deref())?;
            let done: HashMap<String, Option<String>> = {
                let conn = self.db.conn()?;
                let mut st = conn.prepare_cached("SELECT booru, post_id, checked_at FROM booru_checks WHERE md5 = ?1")?;
                let rows = st
                    .query_map([&md5], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?)))?
                    .filter_map(|r| r.ok())
                    .filter(|(_, post, at)| post.is_some() || *at > now() - RECHECK_SECS)
                    .map(|(b, p, _)| (b, p))
                    .collect();
                rows
            };
            for &b in active {
                if done.contains_key(b.key()) {
                    continue;
                }
                // Seen on the booru already (a creator's search, a download).
                let indexed: Option<String> = self
                    .db
                    .conn()?
                    .query_row(
                        "SELECT post_id FROM booru_posts WHERE booru = ?1 AND (md5 = ?2 OR (?3 IS NOT NULL AND sha256 = ?3)) LIMIT 1",
                        params![b.key(), md5, c.sha256.as_ref().map(|s| s.to_ascii_lowercase())],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(id) = indexed {
                    if let Some(sha) = &c.sha256 {
                        let _ = self.db.conn()?.execute(
                            "UPDATE booru_posts SET sha256 = COALESCE(sha256, ?3) WHERE booru = ?1 AND post_id = ?2",
                            params![b.key(), id, sha.to_ascii_lowercase()],
                        );
                    }
                    self.save_check(&md5, b, Some(&id), "index")?;
                    if settings.send_to_hydrus {
                        crate::hydrus_push::booru_posts_changed(self, Some(&md5), c.sha256.as_deref());
                    }
                    found += 1;
                    continue;
                }
                if resting(b) {
                    continue;
                }
                match lookup_md5(&self.http, b, &settings.account(b), &md5).await {
                    Ok(Some(p)) => {
                        save_post(&**self.db.conn()?, &p, c.sha256.as_deref())?;
                        self.save_check(&md5, b, Some(&p.id), "api")?;
                        log::info!("{} has {} as post {}", b.host(), c.dest, p.id);
                        found += 1;
                        // Its tags and link go to Hydrus with the file's
                        // next round (Settings → Boorus decides).
                        if settings.send_to_hydrus {
                            crate::hydrus_push::booru_posts_changed(self, Some(&md5), c.sha256.as_deref());
                        }
                    }
                    Ok(None) => self.save_check(&md5, b, None, "api")?,
                    Err(e) => log::info!("booru lookup on {}: {e}", b.host()),
                }
            }
        }
        Ok(found)
    }

    /// Look up a post's downloaded files now (the post page's button).
    pub async fn booru_lookup_post(self: &Arc<Self>, site: crate::sites::SiteId, service: &str, creator_id: &str, post_id: &str) -> Result<usize> {
        let settings = self.settings().boorus;
        let active = settings.lookup_active();
        if active.is_empty() {
            return Err(Error::other("No booru is on for lookups: turn some on in Settings → Boorus"));
        }
        let files: Vec<Candidate> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT id, dest, name, sha256, md5 FROM library_files
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4 AND missing_at IS NULL",
            )?;
            let rows = st
                .query_map(params![site.as_str(), service, creator_id, post_id], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get(3)?, r.get(4)?))
                })?
                .filter_map(|r| r.ok())
                .filter(|(_, _, name, _, _)| is_media(name))
                .map(|(id, dest, _, sha256, md5)| Candidate { id, dest, sha256, md5 })
                .collect();
            rows
        };
        self.booru_lookup(files, &active).await
    }

    /// The booru posts (with their tags) of one file: a library file, or
    /// given hashes.
    pub fn file_booru_posts(&self, library_id: Option<i64>, md5: Option<String>, sha256: Option<String>) -> Result<Vec<BooruPost>> {
        let conn = self.db.conn()?;
        let (mut md5, mut sha) = (md5, sha256);
        if let Some(id) = library_id {
            if let Some((m, s)) = conn
                .query_row("SELECT md5, sha256 FROM library_files WHERE id = ?1", [id], |r| {
                    Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?))
                })
                .optional()?
            {
                md5 = md5.or(m);
                sha = sha.or(s);
            }
        }
        posts_by_hash(&conn, md5.as_deref(), sha.as_deref())
    }

    /// The boorus with downloaded files (Downloaded's site filter).
    pub fn library_boorus(&self) -> Result<Vec<Booru>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare("SELECT DISTINCT post_id FROM library_files WHERE post_id LIKE 'booru-%' AND missing_at IS NULL")?;
        let mut out: Vec<Booru> = st
            .query_map([], |r| r.get::<_, String>(0))?
            .flatten()
            .filter_map(|p| parse_queue_post_id(&p).map(|(b, _)| b))
            .collect();
        // Rows without hashes still contribute their original source above.
        // Index matches add the other sources for booru downloads, without
        // affecting which files are in the unfiltered library.
        let mut st = conn.prepare(
            "SELECT DISTINCT b.booru FROM library_files l JOIN booru_posts b ON b.md5 = lower(l.md5)
             WHERE l.post_id LIKE 'booru-%' AND l.missing_at IS NULL
             UNION
             SELECT DISTINCT b.booru FROM library_files l JOIN booru_posts b ON b.sha256 = lower(l.sha256)
             WHERE l.post_id LIKE 'booru-%' AND l.missing_at IS NULL",
        )?;
        for key in st.query_map([], |r| r.get::<_, String>(0))? {
            if let Some(b) = Booru::parse(&key?) {
                out.push(b);
            }
        }
        out.sort_by_key(|b| Booru::all().iter().position(|x| x == b));
        out.dedup();
        Ok(out)
    }

    /// What the boorus have of a post's downloaded files.
    pub fn post_boorus(&self, site: crate::sites::SiteId, service: &str, creator_id: &str, post_id: &str) -> Result<Vec<FileBoorus>> {
        let conn = self.db.conn()?;
        let files: Vec<(i64, String, Option<String>, Option<String>)> = conn
            .prepare(
                "SELECT id, url, md5, sha256 FROM library_files
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
            )?
            .query_map(params![site.as_str(), service, creator_id, post_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<_, _>>()?;
        // The boorus asked that had nothing.
        let mut misses = conn.prepare_cached("SELECT booru FROM booru_checks WHERE md5 = ?1 AND post_id IS NULL")?;
        let mut out = Vec::new();
        for (library_id, url, md5, sha256) in files {
            let md5 = md5.map(|m| m.to_ascii_lowercase());
            let sha = sha256.map(|m| m.to_ascii_lowercase());
            let mut not_found = Vec::new();
            let mut posts = posts_by_hash(&conn, md5.as_deref(), sha.as_deref())?;
            if let Some(m) = &md5 {
                for b in misses.query_map([m], |r| r.get::<_, String>(0))?.flatten() {
                    if let Some(b) = Booru::parse(&b) {
                        if !posts.iter().any(|p| p.booru == b) {
                            not_found.push(b);
                        }
                    }
                }
            }
            posts.sort_by_key(|p| Booru::all().iter().position(|b| *b == p.booru));
            out.push(FileBoorus { library_id, url, md5, posts, not_found });
        }
        Ok(out)
    }

    pub fn booru_stats(&self) -> Result<BooruStats> {
        let conn = self.db.conn()?;
        let mut per: BTreeMap<String, (i64, i64)> = BTreeMap::new();
        let mut st = conn.prepare("SELECT booru, COUNT(*), COUNT(post_id) FROM booru_checks GROUP BY booru")?;
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?.flatten() {
            per.insert(row.0, (row.1, row.2));
        }
        let checked: i64 = conn.query_row("SELECT COUNT(DISTINCT md5) FROM booru_checks", [], |r| r.get(0))?;
        let found: i64 = conn.query_row("SELECT COUNT(DISTINCT md5) FROM booru_checks WHERE post_id IS NOT NULL", [], |r| r.get(0))?;
        drop(st);
        drop(conn);
        let active = self.settings().boorus.lookup_active();
        let waiting = self.booru_candidates(&active, 100_000).map(|v| v.len() as i64).unwrap_or(0);
        Ok(BooruStats {
            checked,
            found,
            per_booru: per,
            waiting,
            resting: Booru::all().iter().copied().filter(|b| resting(*b)).collect(),
        })
    }

    /// Forget the booru answers that found nothing, so they're asked again.
    pub fn booru_forget_misses(&self) -> Result<usize> {
        Ok(self.db.conn()?.execute("DELETE FROM booru_checks WHERE post_id IS NULL", [])?)
    }
}

/// Wakes the background lookup early (settings saved, a download done).
pub static WAKE: Lazy<tokio::sync::Notify> = Lazy::new(tokio::sync::Notify::new);

/// Look downloaded files up in the background, a batch at a time.
pub fn spawn(core: Arc<Core>) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(120)).await;
        loop {
            if core.http.network.is_paused() {
                let _ = tokio::time::timeout(Duration::from_secs(60), WAKE.notified()).await;
                continue;
            }
            let s = core.settings().boorus;
            let mut more = false;
            // Hydrus first, every round: the booru links it has cost the
            // boorus nothing.
            let job = crate::activity::start("lookup", "Matching files with Hydrus's booru links");
            let pass = core.booru_hydrus_pass(200).await;
            drop(job);
            match pass {
                Ok(Some((n, found))) => {
                    more |= n == 200;
                    if found > 0 {
                        log::info!("boorus: Hydrus had {found} booru posts");
                    }
                }
                Ok(None) => {}
                Err(e) => log::warn!("boorus via Hydrus: {e}"),
            }
            if s.lookup {
                let active = s.lookup_active();
                match core.booru_candidates(&active, 25) {
                    Ok(files) if !files.is_empty() => {
                        more = files.len() == 25;
                        let _job = crate::activity::start("lookup", format!("MD5 lookup of {} files on the boorus", files.len()));
                        match core.booru_lookup(files, &active).await {
                            Ok(n) if n > 0 => log::info!("boorus: found {n} posts"),
                            Ok(_) => {}
                            Err(e) => log::warn!("boorus: {e}"),
                        }
                    }
                    Ok(_) => {}
                    Err(e) => log::warn!("boorus: {e}"),
                }
            }
            let wait = if more && !Booru::all().iter().all(|b| resting(*b)) { 5 } else { 30 * 60 };
            let _ = tokio::time::timeout(Duration::from_secs(wait), WAKE.notified()).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mismatch_tag_follows_the_bytes_not_the_post_id() {
        let db = r2d2_sqlite::rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE library_files (id INTEGER PRIMARY KEY, post_id TEXT, sha256 TEXT, md5 TEXT);
             CREATE TABLE booru_posts (sha256 TEXT, md5 TEXT);
             INSERT INTO library_files VALUES
                (1, 'booru-xbooru-417', 'changed-sha', 'changed-md5'),
                (2, 'booru-xbooru-417', 'original-sha', 'original-md5'),
                (3, 'booru-xbooru-418', 'unknown-sha', 'actual-md5');
             INSERT INTO booru_posts VALUES
                ('changed-sha', 'original-md5'), ('original-sha', 'original-md5'), ('unknown-sha', NULL);",
        ).unwrap();
        assert!(stored_hash_mismatch(&db, 1));
        assert!(!stored_hash_mismatch(&db, 2));
        assert!(!stored_hash_mismatch(&db, 3));
    }

    #[test]
    fn api_key_goes_without_the_login_cookie() {
        assert_eq!(
            without_session_cookie("cf_clearance=abc; _danbooru2_session=xyz; other=1"),
            "cf_clearance=abc; other=1"
        );
    }
    use serde_json::json;

    #[test]
    fn complex_keyset_requires_real_list_and_pagination_metadata() {
        let v = serde_json::json!({"data":[{"id":"abc"}], "meta":{"next":"opaque"}});
        let (rows, next) = complex_keyset_data(&v).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(next.as_deref(), Some("opaque"));
        for v in [
            serde_json::json!("<html>"),
            serde_json::json!({"data":[{}]}),
            serde_json::json!({"data":[],"meta":{"next":"again"}}),
            serde_json::json!({"data":[{}],"meta":{"next":42}}),
        ] { assert!(complex_keyset_data(&v).is_err()); }
        assert!(complex_keyset_data(&serde_json::json!({"data":[],"meta":{"next":null}})).unwrap().1.is_none());
    }

    #[test]
    fn sankaku_keeps_explicit_zero_but_not_a_missing_count() {
        assert_eq!(sankaku_post_count(&serde_json::json!({"tagName": "fixture"})), None);
        assert_eq!(sankaku_post_count(&serde_json::json!({"total_post_count": 0})), Some(0));
        assert_eq!(sankaku_post_count(&serde_json::json!({"total_post_count": -1, "post_count": "7"})), Some(7));
        assert_eq!(sankaku_post_count(&serde_json::json!({"total_post_count": 19, "post_count": 7})), Some(19));
    }

    #[test]
    fn sankaku_file_fetched_apart() {
        // Idol Complex's list (December 2026): no file_url key at all.
        let r = b("idolcomplex");
        let p = json!({"id": "9krZVY1Drg8", "status": "active", "file_type": "video/mp4",
            "preview_url": "https://iv.sankakucomplex.com/data/preview/03/81/x.avif", "is_premium": false});
        let post = parse_sankaku(r, &p).unwrap();
        assert_eq!(post.file_url, None);
        assert_eq!(post.hidden, None);
        assert_eq!(post.file_type.as_deref(), Some("video/mp4"));
        // Sankaku's own: file_url null for guests is still hidden.
        let p = json!({"id": "abc", "status": "active", "file_url": null});
        let post = parse_sankaku(b("sankaku"), &p).unwrap();
        assert_eq!(post.hidden.as_deref(), Some("level"));
        assert_eq!(post.file_type, None);
    }

    #[test]
    fn paheal_pages() {
        // Markup from rule34.paheal.net (December 2026).
        let r = b("paheal");
        let list = "<section id='image-list'><div class='blockbody'><div class='shm-image-list ' data-query='search=Overlook'><div class='shm-thumb thumb' data-mime='image/jpeg' data-tags='bna_v5 ellis_hudson overlook' data-post-id='7540719'><a class='shm-thumb-link' href='/post/view/7540719'><img id='thumb_7540719' title='BNA_V5 Ellis_Hudson Overlook\n2048x1365 // 261KB // jpg\n2026-12-12T22:11:41+00:00' alt='BNA_V5 Ellis_Hudson Overlook\n2048x1365 // 261KB // jpg\n2026-12-12T22:11:41+00:00' style='width: 192px; aspect-ratio: 192/127;' src='https://r34t.paheal.net/ff/d4/ffd4909de1b246c081eafa94562a2ed4' loading='lazy' /></a><br /><a href='https://r34i.paheal-cdn.net/ff/d4/ffd4909de1b246c081eafa94562a2ed4'>File Only</a><span class='need-del'> - <a href='#' onclick='image_hash_ban(7540719); return false;'>Ban</a></span></div><div class='shm-thumb thumb' data-mime='video/mp4' data-tags='animated blender illari' data-post-id='7540354'><a class='shm-thumb-link' href='/post/view/7540354'><img id='thumb_7540354' title='animated blender Illari\n1280x720, 25s // 3.4MB // mp4\n2026-12-12T10:26:52+00:00' style='width: 192px;' src='https://r34t.paheal.net/11/ef/11ef9d03ba1ab78d2c95e99af3fe9fb3' loading='lazy' /></a><br /><a href='https://r34i.paheal-cdn.net/11/ef/11ef9d03ba1ab78d2c95e99af3fe9fb3'>File Only</a></div></div></div></section><section id='paginator'><div class='blockbody'>First | Prev | <a href='/post/list/Overlook/280'>Random</a> | <a href='/post/list/Overlook/2'>Next</a>";
        let posts = parse_shimmie_list(r, list);
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0].id, "7540719");
        assert_eq!(posts[0].md5.as_deref(), Some("ffd4909de1b246c081eafa94562a2ed4"));
        assert_eq!(posts[0].file_url.as_deref(), Some("https://r34i.paheal-cdn.net/ff/d4/ffd4909de1b246c081eafa94562a2ed4#.jpg"));
        assert_eq!(posts[0].preview_url.as_deref(), Some("https://r34t.paheal.net/ff/d4/ffd4909de1b246c081eafa94562a2ed4"));
        assert_eq!(posts[0].width, Some(2048));
        assert_eq!(posts[0].height, Some(1365));
        assert_eq!(posts[0].tags, vec!["bna v5", "ellis hudson", "overlook"]);
        assert_eq!(url_ext(posts[1].file_url.as_deref().unwrap()).as_deref(), Some("mp4"));
        assert_eq!(posts[0].sample_url, posts[0].file_url);
        assert_eq!(posts[1].sample_url, None);
        assert_eq!(posts[1].width, Some(1280));
        assert_eq!(url_ext("https://x.net/a/b.jpg?x=1").as_deref(), Some("jpg"));
        assert_eq!(url_ext("https://x.net/a/b"), None);
        assert_eq!(Booru::for_url("https://r34i.paheal-cdn.net/ff/d4/x"), Some(r));
        assert_eq!(Booru::for_url("https://r34t.paheal.net/ff/d4/x"), Some(r));
        assert!(list.contains("/2'>Next<"));
        let view = "<title>Post 7538170: Domina Overlook Poorlighting</title><meta property='og:url' content='https://rule34.paheal.net/post/view/7538170' /><a href='/post/list/Overlook/1' class='tag' title='View all posts tagged Overlook'>Overlook</a><section id='handle_image_media'><div class='blockbody'><div id='shm_post_media' data-handler='handle_image' data-mime='image/jpeg' data-source='https://x.com/a/status/1' data-tags='Domina Overlook Poorlighting'><img id='main_image' class='shm-main-image' alt='main image' src='https://r34i.paheal-cdn.net/f4/de/f4de2e0d30ea14c76aa4e6b0a96976db' data-width='675' data-height='1200' data-mime='image/jpeg' /></div></div></section><input type='hidden' name='image_id' value='7538170' /><tr data-row='Info'><th width='50px'>Info</th><td>675x1200 // 102KB // jpg</td></tr>";
        let p = parse_shimmie_view(r, view).unwrap();
        assert_eq!(p.id, "7538170");
        assert_eq!(p.tags, vec!["domina", "overlook", "poorlighting"]);
        assert_eq!(p.md5.as_deref(), Some("f4de2e0d30ea14c76aa4e6b0a96976db"));
        assert_eq!(p.file_url.as_deref(), Some("https://r34i.paheal-cdn.net/f4/de/f4de2e0d30ea14c76aa4e6b0a96976db#.jpg"));
        assert_eq!(p.width, Some(675));
        assert_eq!(p.height, Some(1200));
        // A video's page: the thumbnail from its MD5, like the list's.
        let view = "<title>Post 7540354: animated blender Illari</title><section id='handle_image_media'><video id='main_image' controls><source src='https://r34i.paheal-cdn.net/11/ef/11ef9d03ba1ab78d2c95e99af3fe9fb3' type='video/mp4'></video></section><input type='hidden' name='image_id' value='7540354' /><tr data-row='Info'><th width='50px'>Info</th><td>1280x720, 25s // 3.4MB // mp4</td></tr>";
        let p = parse_shimmie_view(r, view).unwrap();
        assert_eq!(p.preview_url.as_deref(), Some("https://r34t.paheal.net/11/ef/11ef9d03ba1ab78d2c95e99af3fe9fb3"));
        assert_eq!(p.sample_url, None);
    }

    #[test]
    fn shimmie_pages() {
        let r = b("rule34hentai");
        let list = r#"<a href='/post/view/719698' class='thumb shm-thumb shm-thumb-link ' data-tags='3d animated the_witcher_3:_wild_hunt' data-height='720' data-width='1280' data-mime='video/mp4' data-post-id='719698'><img id='thumb_719698' title='x' height='118' width='210' src='/_thumbs/91698a0961a9dd80e82d03e9e1d570fe/thumb.jpg?rtv=1'></a>"#;
        let posts = parse_shimmie_list(r, list);
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].id, "719698");
        assert_eq!(posts[0].md5.as_deref(), Some("91698a0961a9dd80e82d03e9e1d570fe"));
        assert_eq!(posts[0].file_url.as_deref(), Some("https://rule34hentai.net/_images/91698a0961a9dd80e82d03e9e1d570fe/719698.mp4"));
        assert_eq!(posts[0].tags, vec!["3d", "animated", "the witcher 3: wild hunt"]);
        assert_eq!(posts[0].width, Some(1280));
        let view = r#"<title>Post 719699: 3D Ivy_Valentine</title><img alt='main image' class='shm-main-image' id='main_image' src='/_images/e219c6bea607c188ba09d3a9b6d4a123/719699%20-%203D.jpg' data-width='2550' data-height='3300'>
            <a class="tag_name" href="/post/list/3D/1">3D</a><a class="tag_name" href="/post/list/Ivy_Valentine/1">Ivy Valentine</a>
            <th>Rating</th>
				<td>
					Explicit"#;
        let p = parse_shimmie_view(r, view).unwrap();
        assert_eq!(p.id, "719699");
        assert_eq!(p.url, "https://rule34hentai.net/post/view/719699");
        assert_eq!(p.md5.as_deref(), Some("e219c6bea607c188ba09d3a9b6d4a123"));
        assert_eq!(p.file_url.as_deref(), Some("https://rule34hentai.net/_images/e219c6bea607c188ba09d3a9b6d4a123/719699%20-%203D.jpg"));
        assert_eq!(p.tags, vec!["3d", "ivy valentine", "rating:explicit"]);
        assert_eq!((p.width, p.height), (Some(2550), Some(3300)));
        assert!(parse_shimmie_view(r, list).is_none());
        assert_eq!(r.search_url("a_b c"), "https://rule34hentai.net/post/list/a_b+c/1");
        assert_eq!(Booru::from_post_url("https://rule34hentai.net/post/view/5"), Some((r, "5".into())));
        assert_eq!(Booru::from_post_url("https://sakugabooru.com/post/show/7"), Some((b("sakugabooru"), "7".into())));
    }

    #[test]
    fn gelbooru_links_without_file_url() {
        let t = b("tbib");
        let p = parse_gelbooru(t, &json!([{"id": 3, "hash": "ab", "directory": 6700, "image": "55a2.png", "tags": "x"}]), &HashMap::new(), &t.fam().tag_types).unwrap();
        assert_eq!(p.file_url.as_deref(), Some("https://tbib.org/images/6700/55a2.png"));
        assert_eq!(p.preview_url.as_deref(), Some("https://tbib.org/thumbnails/6700/thumbnail_55a2.jpg"));
        assert_eq!(p.sample_url, None);
        let p = parse_gelbooru(t, &json!([{"id": 3, "hash": "ab", "directory": 6700, "image": "55a2.png", "sample": true, "tags": "x"}]), &HashMap::new(), &t.fam().tag_types).unwrap();
        assert_eq!(p.sample_url.as_deref(), Some("https://tbib.org/samples/6700/sample_55a2.jpg"));
    }

    fn b(key: &str) -> Booru {
        Booru::parse(key).unwrap()
    }

    fn kinds(pairs: &[(&str, &str)]) -> Kinds {
        pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    /// A booru download's queue post id reads back as its booru and post.
    #[test]
    fn only_known_booru_placeholders_use_the_saved_extension() {
        let name = |post, stem, dest| super::resolved_saved_name(post, stem, dest);
        assert_eq!(name("booru-rule34us-1", "1.bin", r"X:\Library\hash.MP4").as_deref(), Some("1.mp4"));
        assert_eq!(name("booru-rule34us-1", "1.bin", "hash.webm").as_deref(), Some("1.webm"));
        assert_eq!(name("booru-rule34us-1", "1.bin", "hash.png").as_deref(), Some("1.png"));
        assert_eq!(name("booru-rule34us-1", "1.bin", "hash.bin"), None);
        assert_eq!(name("booru-rule34us-1", "1.bin", "no-extension"), None);
        assert_eq!(name("booru-rule34us-1", "1.bin", "hash.flac").as_deref(), Some("1.flac"));
        assert_eq!(name("booru-rule34us-1", "1.bin", "hash.something").as_deref(), Some("1.something"));
        assert_eq!(name("booru-rule34us-1", "something.bin", "hash.mp4"), None);
        assert_eq!(name("booru-rule34us-1", "1.webm", "hash.mp4"), None);
        assert_eq!(name("1", "1.bin", "hash.mp4"), None);
    }

    #[test]
    fn queue_post_ids_read_back() {
        let x = Booru::all()[0];
        let p = BooruPost {
            page_file: false,
            booru: x,
            id: "4242".into(),
            url: x.post_url("4242"),
            md5: None,
            tags: vec![],
            sources: vec![],
            file_url: None,
            width: None,
            height: None,
            via_hydrus: false,
            preview_url: None,
            sample_url: None,
            hidden: None,
            created: None,
            file_type: None,
        };
        assert_eq!(parse_queue_post_id(&queue_post_id(&p)), Some((x, "4242".to_string())));
        assert_eq!(parse_queue_post_id("12345"), None);
        let mut p = sankaku_fixture();
        p.id = "17".into();
        assert_eq!(post_num(&p), 17);
        assert_eq!(post_num(&sankaku_fixture()), 1795907615);
        p.id = "x".into();
        p.created = None;
        assert_eq!(post_num(&p), 0);
    }

    fn sankaku_fixture() -> BooruPost {
        let v = serde_json::json!({
            "id": "9PMw6WK22RB", "md5": "52B6EA098C38BDD2A9FA5E0DDFB02ABB", "rating": "e", "status": "active",
            "source": "removed", "width": 2500, "height": 2500, "file_url": "https://v.sankakucomplex.com/data/52/b6/x.png?e=1",
            "preview_url": "https://v.sankakucomplex.com/data/preview/52/b6/x.avif?e=1",
            "created_at": {"json_class": "Time", "s": 1795907615, "n": 0},
            "tags": [
                {"tagName": "indivisible", "name": "Indivisible", "type": 3},
                {"tagName": "ren_(indivisible)", "type": 4},
                {"tagName": "dross", "type": 1},
                {"tagName": "1girl", "type": 0},
                {"tagName": "high_resolution", "type": 9}
            ]
        });
        parse_sankaku(b("sankaku"), &v).unwrap()
    }

    #[test]
    fn bot_checks() {
        assert!(bot_check("<!DOCTYPE html><html><head><title>Just a moment...</title>"));
        assert!(bot_check("<!DOCTYPE html>\n<html>\n<head>\n<title>booru.allthefallen.moe | Verification</title>"));
        assert!(!bot_check("<posts count=\"3\">"));
        assert!(!bot_check("[{\"id\": 1}]"));
    }

    #[test]
    fn sankaku_posts() {
        let p = sankaku_fixture();
        assert_eq!(p.id, "9PMw6WK22RB");
        assert_eq!(p.url, "https://chan.sankakucomplex.com/posts/9PMw6WK22RB");
        assert_eq!(p.md5.as_deref(), Some("52b6ea098c38bdd2a9fa5e0ddfb02abb"));
        assert_eq!(
            p.tags,
            ["creator:dross", "series:indivisible", "character:ren (indivisible)", "meta:high resolution", "1girl", "rating:explicit"]
        );
        assert!(p.sources.is_empty());
        assert_eq!(p.hidden, None);
        assert_eq!(Booru::from_post_url("https://sankaku.app/posts/9PMw6WK22RB"), Some((b("sankaku"), "9PMw6WK22RB".into())));
        assert_eq!(Booru::from_post_url("https://www.idolcomplex.com/posts/1QaE34pxR9L"), Some((b("idolcomplex"), "1QaE34pxR9L".into())));
        assert_eq!(Booru::for_url("https://iv.sankakucomplex.com/data/65/9c/x.jpg"), Some(b("idolcomplex")));
        assert_eq!(Booru::for_url("https://v.sankakucomplex.com/data/65/9c/x.jpg"), Some(b("sankaku")));
        // A guest gets no file for some posts.
        let v = serde_json::json!({"id": "a1", "status": "active", "file_url": null, "tags": []});
        assert_eq!(parse_sankaku(b("sankaku"), &v).unwrap().hidden.as_deref(), Some("level"));
    }

    /// The merged listing takes the boorus in turn and shows each file once,
    /// preferring a post with a file and keeping the others as `also`.
    #[test]
    fn merged_pages_show_each_file_once() {
        let all = Booru::all();
        let (a, b) = (all[0], all[1]);
        let listed = |x: Booru, id: &str, md5: &str, file: bool| BooruListed {
            post: BooruPost {
                page_file: false,
                booru: x,
                id: id.into(),
                url: x.post_url(id),
                md5: Some(md5.into()),
                tags: vec![],
                sources: vec![],
                file_url: file.then(|| "https://x/f.png".into()),
                width: None,
                height: None,
                via_hydrus: false,
                preview_url: None,
                sample_url: None,
                hidden: None,
                created: None,
                file_type: None,
            },
            downloaded: false,
            library_id: None,
            queued: false,
            blocked: id == "b2",
            site_post: None,
            tag_blocked: None,
            also: vec![],
        };
        let out = merge_pages(vec![
            vec![listed(a, "a1", "AA", false), listed(a, "a2", "bb", true)],
            vec![listed(b, "b1", "aa", true), listed(b, "b2", "BB", true), listed(b, "b3", "cc", true)],
        ]);
        let ids: Vec<&str> = out.iter().map(|p| p.post.id.as_str()).collect();
        assert_eq!(ids, ["b1", "a2", "b3"]);
        assert_eq!(out[0].also[0].id, "a1");
        assert_eq!(out[1].also[0].id, "b2");
        assert!(out[1].blocked);
    }

    /// data/boorus.json loads, every booru's family exists, keys are unique,
    /// and each booru's post URLs are recognized as its own.
    #[test]
    fn catalog_is_sound() {
        let all = Booru::all();
        assert!(all.len() >= 9);
        let mut keys: Vec<&str> = all.iter().map(|b| b.key()).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), all.len(), "duplicate booru keys");
        for &x in all {
            assert!(CATALOG.families.contains_key(&x.family()), "{x:?}: no such family");
            assert!(x.def().pace_ms >= 500, "{x:?}: pace too fast");
            // rule34.us and rule34.xyz show no rating per post.
            let unrated = matches!(x.family(), Family::Rule34us | Family::Rule34xyz);
            assert!(unrated || !x.fam().ratings.is_empty(), "{x:?}: no ratings");
            assert_eq!(Booru::from_post_url(&x.post_url("31")), Some((x, "31".into())), "{x:?}");
            assert_eq!(serde_json::to_string(&x).unwrap(), format!("\"{}\"", x.key()));
            assert!(x.search_url("a b").contains("a%20b") || x.search_url("a b").contains("a+b") || x.search_url("a b").ends_with("/a|b"), "{x:?}: searchUrl needs {{tags}}");
            assert!(x.def().group.is_some() || Booru::is_booru_host(&format!("https://img.{}/x.jpg", x.host())));
            assert_eq!(Booru::from_source(&x.source_key()), Some(x));
        }
        // File servers on other hosts belong to their booru (the first
        // listed that has them, for boorus sharing servers).
        assert_eq!(Booru::for_url("https://cdn.donmai.us/original/ab/cd/x.jpg"), Some(b("danbooru")));
        assert_eq!(Booru::for_url("https://img3.gelbooru.com/images/ab/cd/x.jpg"), Some(b("gelbooru")));
        assert_eq!(Booru::for_url("https://static1.e621.net/data/ab/cd/x.png"), Some(b("e621")));
        assert_eq!(Booru::for_url("https://kemono.cr/data/ab/cd/x.png"), None);
        assert_eq!(Booru::for_url("https://notdonmai.us/x.png"), None);
        assert_eq!(Booru::from_source("kemono"), None);
        let p = booru_file_path("/dl", "ABcd0123", "png");
        assert_eq!(p, std::path::Path::new("/dl/Boorus/fab/abcd0123.png"));
        assert!(is_booru_post("booru-danbooru-5") && !is_booru_post("12345"));
        let l = |u: &str| parse_link(u).map(|(b, q)| (b.key().to_string(), q));
        let is = |k: &str, q: &str| Some((k.to_string(), q.to_string()));
        assert_eq!(l("https://danbooru.donmai.us/posts/123?q=x"), is("danbooru", "id:123"));
        assert_eq!(l("https://danbooru.donmai.us/posts?tags=fugtrup+rating%3Ae"), is("danbooru", "fugtrup rating:e"));
        assert_eq!(l("https://gelbooru.com/index.php?page=post&s=view&id=55"), is("gelbooru", "id:55"));
        assert_eq!(l("https://gelbooru.com/index.php?page=post&s=list&tags=fugtrup"), is("gelbooru", "fugtrup"));
        assert_eq!(l("https://rule34.xxx/index.php?page=post&s=view&id=7"), is("rule34", "id:7"));
        assert_eq!(l("https://e621.net/posts/9"), is("e621", "id:9"));
        assert_eq!(l("https://yande.re/post/show/4"), is("yandere", "id:4"));
        assert_eq!(l("https://yande.re/post?tags=a_b"), is("yandere", "a_b"));
        assert_eq!(l("https://rule34.us/index.php?r=posts/view&id=3"), is("rule34us", "id:3"));
        assert_eq!(l("https://rule34.us/index.php?r=posts/index&q=fugtrup"), is("rule34us", "fugtrup"));
        assert_eq!(l("https://rule34hentai.net/post/view/12"), is("rule34hentai", "id:12"));
        assert_eq!(l("https://rule34hentai.net/post/list/fugtrup/1"), is("rule34hentai", "fugtrup"));
        assert_eq!(l("https://rule34.xyz/post/321"), is("rule34xyz", "id:321"));
        assert_eq!(l("https://chan.sankakucomplex.com/en/posts/aB3x"), is("sankaku", "id:aB3x"));
        assert_eq!(l("https://chan.sankakucomplex.com/?tags=fugtrup"), is("sankaku", "fugtrup"));
        assert_eq!(l("https://danbooru.donmai.us/wiki_pages/x"), None);
        assert_eq!(l("https://example.com/posts/1"), None);
        assert_eq!(crate::sources::source_of("https://cdn.donmai.us/x.jpg", "kemono"), "booru-danbooru");
    }

    #[test]
    fn danbooru_hidden_posts_from_their_page() {
        let b = Booru::parse("bleachbooru").unwrap();
        let v = serde_json::json!({"id": 114400, "is_deleted": true, "is_banned": false, "rating": "e",
            "tag_string_artist": "cherriness", "media_asset": {"is_public": true}});
        let p = parse_danbooru(b, &v).unwrap();
        assert_eq!(p.hidden.as_deref(), Some("deleted"));
        assert!(p.page_file);
        let v = serde_json::json!({"id": 1, "is_pending": true, "media_asset": {"is_public": true}});
        assert!(parse_danbooru(b, &v).unwrap().page_file);
        let v = serde_json::json!({"id": 1, "is_banned": true, "is_deleted": true});
        assert!(!parse_danbooru(b, &v).unwrap().page_file);

        let md5 = "0123456789abcdef0123456789abcdef";
        let live = format!(r#"<section id="image-container" data-file-url="https://x.org/data/original/01/23/{md5}.png" data-preview-file-url="https://x.org/data/180x180/01/23/{md5}.jpg">"#);
        let (file, m, preview) = parse_danbooru_page(&live);
        assert_eq!(file.as_deref(), Some(format!("https://x.org/data/original/01/23/{md5}.png").as_str()));
        assert_eq!(m.as_deref(), Some(md5));
        assert!(preview.unwrap().contains("180x180"));
        // Deleted: only the sample is shown, and it isn't taken for the file.
        let gone = r#"<img width="850" id="image" src="https://x.org/data/sample/01/23/sample-abc.jpg" alt="">"#;
        let (file, _, preview) = parse_danbooru_page(gone);
        assert!(file.is_none());
        assert_eq!(preview.as_deref(), Some("https://x.org/data/sample/01/23/sample-abc.jpg"));
    }

    #[test]
    fn booru_org_boards() {
        assert_eq!(board_name("Tab"), Some("tab".into()));
        assert_eq!(board_name("https://booru.org/tab/index.php?page=post"), Some("tab".into()));
        assert_eq!(board_name("tab.booru.org"), Some("tab".into()));
        assert_eq!(board_name("https://img.booru.org/x"), None);
        assert_eq!(board_name("a b"), None);
        assert!(BOARD_DIRECTORY.len() > 2000);
        register_boards(&["tab".into()]);
        let b = Booru::parse("borg-tab").unwrap();
        assert_eq!(b.family(), Family::Gelbooru01);
        // A board's posts read back even when it isn't added.
        assert!(Booru::parse("borg-zzunlisted").is_some());
        assert_eq!(Booru::for_url("https://img.booru.org/tab//images/176/f30c.jpg"), Some(b));
        assert_eq!(Booru::for_url("https://tab.booru.org/index.php"), Some(b));
        assert_eq!(b.post_url("9"), "https://booru.org/tab/index.php?page=post&s=view&id=9");
        assert_eq!(Booru::from_post_url(&b.post_url("9")), Some((b, "9".into())));
        assert!(b.search_url("cat").starts_with("https://booru.org/tab/index.php?page=post&s=list&tags=cat"));

        let list = r#"<span class="thumb"><a id="p175161" href="index.php?page=post&amp;s=view&amp;id=175161"><img src="https://thumbs.booru.org/tab/thumbnails//176/thumbnail_f30c2e3be8362db0c09b84f7a28bef2471996d8a.jpg" alt="post" border="0" title=" /an/ an animal cat_kitty  score:4 rating:Safe"/></a>
<a href="?page=post&amp;s=list&amp;tags=all&amp;pid=175080" alt="last page">"#;
        let posts = parse_g01_list(b, list);
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].id, "175161");
        assert!(posts[0].tags.contains(&"cat kitty".to_string()) && posts[0].tags.contains(&"rating:safe".to_string()));
        assert!(!posts[0].tags.iter().any(|t| t.starts_with("score")));
        assert_eq!(last_page(&G01_LAST, list), Some(175080));

        let view = "          Size: 1250x1445 <br />\n          Source: https://x.com/a <br />\n          Rating: Questionable <br />\n\
<img alt=\"img\" src=\"https://img.booru.org/tab//images/176/f30c2e3be8362db0c09b84f7a28bef2471996d8a.jpg\" id=\"image\"/>\n\
<textarea id=\"tags\" name=\"tags\" cols=\"40\" rows=\"5\">/an/ an animal cat</textarea>";
        let p = parse_g01_view(b, "175161", view).unwrap();
        assert_eq!(p.file_url.as_deref(), Some("https://img.booru.org/tab//images/176/f30c2e3be8362db0c09b84f7a28bef2471996d8a.jpg"));
        assert_eq!(p.preview_url.as_deref(), Some("https://thumbs.booru.org/tab/thumbnails//176/thumbnail_f30c2e3be8362db0c09b84f7a28bef2471996d8a.jpg"));
        assert_eq!((p.width, p.height), (Some(1250), Some(1445)));
        assert_eq!(p.sources, vec!["https://x.com/a".to_string()]);
        assert!(p.tags.contains(&"rating:questionable".to_string()) && p.tags.contains(&"cat".to_string()));
    }

    #[test]
    fn post_urls_are_recognized() {
        assert_eq!(Booru::from_post_url("https://danbooru.donmai.us/posts/123?q=x"), Some((b("danbooru"), "123".into())));
        assert_eq!(Booru::from_post_url("https://gelbooru.com/index.php?page=post&s=view&id=55"), Some((b("gelbooru"), "55".into())));
        assert_eq!(Booru::from_post_url("https://rule34.xxx/index.php?page=post&s=view&id=9"), Some((b("rule34"), "9".into())));
        assert_eq!(Booru::from_post_url("https://e621.net/posts/77"), Some((b("e621"), "77".into())));
        assert_eq!(Booru::from_post_url("https://yande.re/post/show/42"), Some((b("yandere"), "42".into())));
        assert_eq!(Booru::from_post_url("https://konachan.net/post/show/4"), Some((b("konachan"), "4".into())));
        assert_eq!(Booru::from_post_url("https://danbooru.donmai.us/posts?tags=x"), None);
        assert_eq!(Booru::from_post_url("https://kemono.cr/patreon/user/1/post/2"), None);
    }

    #[test]
    fn answers_become_posts() {
        let d = parse_danbooru(
            b("danbooru"),
            &json!([{"id": 5, "md5": "ab", "tag_string_artist": "some_artist", "tag_string_character": "a_b",
                     "tag_string_copyright": "series_x", "tag_string_general": "1girl long_hair", "tag_string_meta": "highres",
                     "rating": "s", "source": "https://patreon.com/posts/1", "file_url": "https://cdn/x.png",
                     "image_width": 100, "image_height": 50}]),
        )
        .unwrap();
        assert_eq!(d.url, "https://danbooru.donmai.us/posts/5");
        // Danbooru's "s" is sensitive, not safe.
        assert_eq!(
            d.tags,
            vec!["creator:some artist", "series:series x", "character:a b", "meta:highres", "1girl", "long hair", "rating:sensitive"]
        );
        assert!(parse_danbooru(b("danbooru"), &json!([])).is_none());

        let g = b("gelbooru");
        let k = kinds(&[("the_artist", "1"), ("odd", "6")]);
        let p = parse_gelbooru(
            g,
            &json!({"@attributes": {"count": 1}, "post": [{"id": 9, "md5": "ab", "tags": "cat the_artist odd", "rating": "general", "source": ""}]}),
            &k,
            &g.fam().tag_types,
        )
        .unwrap();
        assert_eq!(p.tags, vec!["creator:the artist", "cat", "odd", "rating:general"]);
        assert!(parse_gelbooru(g, &json!({"@attributes": {"count": 0}}), &k, &g.fam().tag_types).is_none());
        let r34 = b("rule34");
        let r = parse_gelbooru(r34, &json!([{"id": "3", "hash": "cd", "tags": " x y ", "rating": "explicit"}]), &k, &g.fam().tag_types).unwrap();
        assert_eq!((r.id.as_str(), r.md5.as_deref()), ("3", Some("cd")));
        assert!(parse_gelbooru(r34, &Value::Null, &k, &g.fam().tag_types).is_none());
        let page = kinds(&[("z", "copyright")]);
        let s = parse_gelbooru(b("safebooruorg"), &json!([{"id": 1, "tags": "a z"}]), &page, &g.fam().page_tag_types).unwrap();
        assert_eq!(s.tags, vec!["series:z", "a"]);

        let e6 = b("e621");
        let e = parse_e621(
            e6,
            &json!([{"id": 1, "files": {"meta": {"md5": "ef"}, "original": {"url": "https://u", "width": 1, "height": 2}},
                    "tags": {"general": ["solo"], "artist": ["an_artist"], "contributor": ["helper"], "species": ["fox"]},
                    "rating": "s", "sources": ["https://x"]}]),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(e.tags, vec!["creator:an artist", "species:fox", "solo", "rating:safe"]);
        assert_eq!((e.md5.as_deref(), e.width), (Some("ef"), Some(1)));
        assert!(parse_e621(e6, &json!({"posts": []}), &HashMap::new()).is_none());
        let old = parse_e621(e6, &json!({"posts": [{"id": 3, "file": {"md5": "aa", "url": "https://o"}, "tags": {"artist": ["x"]}}]}), &HashMap::new()).unwrap();
        assert_eq!((old.tags.as_slice(), old.md5.as_deref()), (&["creator:x".to_string()][..], Some("aa")));
        let n = parse_e621(e6, &json!([{"id": 2, "tags": ["an_artist", "fox", "solo"], "rating": "e"}]), &kinds(&[("an_artist", "1"), ("fox", "5")])).unwrap();
        assert_eq!(n.tags, vec!["creator:an artist", "species:fox", "solo", "rating:explicit"]);

        let x = xml_tag_kinds(r#"<tags><tag type="1" count="1" name="shin_inoh" id="437"/><tag type="4" name="a&amp;b"/></tags>"#);
        assert_eq!((x["shin_inoh"].as_str(), x["a&b"].as_str()), ("1", "4"));

        let h = html_tag_kinds(
            r#"<li class="tag-type-artist"><a href="/artist/show?name=a">?</a> <a href="/post?tags=a_%28x%29">a (x)</a></li>
               <li class="tag-type-copyright tag"><a href="index.php?page=wiki&s=list&search=z">?</a>
               <a href="index.php?page=post&amp;s=list&amp;tags=z">z</a></li><li class="tag-type-general"><a href="/post?tags=b">b</a>"#,
        );
        assert_eq!((h["a_(x)"].as_str(), h["z"].as_str(), h["b"].as_str()), ("artist", "copyright", "general"));
        let m = parse_moebooru(b("yandere"), &json!([{"id": 8, "md5": "aa", "tags": "b a_(x)", "rating": "s"}]), &h).unwrap();
        assert_eq!(m.url, "https://yande.re/post/show/8");
        assert_eq!(m.tags, vec!["creator:a (x)", "b", "rating:safe"]);
    }

    #[test]
    fn only_media_files_are_looked_up() {
        assert!(is_media("a.PNG") && is_media("b.webm"));
        assert!(!is_media("c.zip") && !is_media("d.psd") && !is_media("noext"));
    }
}

/// A tag suggested while typing a booru search.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TagSuggestion {
    /// As typed in a search (underscores).
    pub name: String,
    /// Posts with it on the booru, or (from stored posts) seen here.
    pub count: i64,
    /// "creator", "series", "character", "species", "meta" or "".
    pub kind: String,
    /// From the booru's own tag list (else from posts seen here).
    pub remote: bool,
}

/// Answers of the boorus' tag lookups (booru, prefix) → tags, kept a day.
static TAG_CACHE: Lazy<Mutex<HashMap<(Booru, String), (Instant, Vec<TagSuggestion>)>>> =
    Lazy::new(Default::default);

fn kind_of_category(f: Family, n: i64) -> &'static str {
    match (f, n) {
        (_, 1) => "creator",
        (_, 3) => "series",
        (_, 4) => "character",
        (Family::E621, 5) => "species",
        (Family::E621, 7) | (Family::Danbooru | Family::Gelbooru, 5) => "meta",
        _ => "",
    }
}

/// Tags of posts stored here that start with `prefix` (namespaces left
/// out), most used first. No network request.
fn local_tag_suggestions(conn: &crate::db::Conn, prefix: &str, limit: usize) -> Result<Vec<TagSuggestion>> {
    let p = prefix.replace('_', " ").to_lowercase();
    // Skip decoding JSON in rows that cannot match a plain ASCII prefix.
    // Retain the exact tag checks, including for escaped or non-ASCII tags.
    let prefilter = p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b' ').then_some(p.as_str());
    let packed: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM booru_tag_storage)", [], |r| r.get(0),
    )?;
    let sql = if packed {
        "SELECT name, uses FROM booru_tag_names
         WHERE uses > 0 AND (name LIKE ?1 ESCAPE '\\' OR name LIKE ?2 ESCAPE '\\')
           AND ?4 IS ?4 ORDER BY uses DESC, name LIMIT ?3"
    } else {
        "SELECT j.value, COUNT(*) AS n FROM booru_posts, json_each(booru_posts.tags) j
         WHERE (?4 IS NULL OR instr(lower(booru_posts.tags), ?4) > 0 OR instr(booru_posts.tags, char(92) || 'u') > 0)
           AND (j.value LIKE ?1 ESCAPE '\\' OR j.value LIKE ?2 ESCAPE '\\')
         GROUP BY j.value ORDER BY n DESC, j.value LIMIT ?3"
    };
    let mut st = conn.prepare_cached(sql)?;
    let esc = p.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
    let rows = st
        .query_map(params![format!("{esc}%"), format!("%:{esc}%"), limit as i64 * 2, prefilter], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut out: Vec<TagSuggestion> = Vec::new();
    for (t, n) in rows {
        let (ns, bare) = match t.split_once(':') {
            Some((ns, b)) if !ns.contains(' ') => (ns, b),
            _ => ("", t.as_str()),
        };
        if ns == "rating" || !bare.starts_with(&p) {
            continue;
        }
        let name = bare.replace(' ', "_");
        if !out.iter().any(|x| x.name == name) {
            out.push(TagSuggestion { name, count: n, kind: ns.to_string(), remote: false });
        }
    }
    out.truncate(limit);
    Ok(out)
}

/// The booru's own tag lookup: tags starting with `prefix`, by post count.
/// None for boorus without one StashDDL knows.
pub(crate) async fn remote_tag_suggestions(
    http: &crate::http::Http,
    b: Booru,
    acct: &BooruAccount,
    prefix: &str,
) -> Result<Option<Vec<TagSuggestion>>> {
    let base = b.api_base();
    let pat = format!("{}*", prefix.to_lowercase());
    let f = b.family();
    let item = |name: Option<&str>, count: Option<i64>, cat: Option<i64>| {
        name.map(|n| TagSuggestion {
            name: n.to_string(),
            count: count.unwrap_or(0),
            kind: kind_of_category(f, cat.unwrap_or(0)).into(),
            remote: true,
        })
    };
    let num = |v: &Value, k: &str| v.get(k).and_then(|x| x.as_i64().or_else(|| x.as_str().and_then(|s| s.parse().ok())));
    let list = match f {
        Family::Danbooru | Family::E621 => {
            let v = get(
                http,
                b,
                acct,
                &format!("{base}/tags.json"),
                &[
                    ("search[name_matches]", pat),
                    ("search[order]", "count".into()),
                    ("search[hide_empty]", "true".into()),
                    ("limit", "10".into()),
                ],
            )
            .await?;
            v.as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| item(t.get("name").and_then(Value::as_str), num(t, "post_count"), num(t, "category")))
                .collect()
        }
        Family::Moebooru => {
            let v = get(
                http,
                b,
                acct,
                &format!("{base}/tag.json"),
                &[("name", pat), ("order", "count".into()), ("limit", "10".into())],
            )
            .await?;
            v.as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| item(t.get("name").and_then(Value::as_str), num(t, "count"), num(t, "type")))
                .collect()
        }
        Family::Gelbooru => {
            let v = get(
                http,
                b,
                acct,
                &format!("{base}/index.php"),
                &[
                    ("page", "dapi".into()),
                    ("s", "tag".into()),
                    ("q", "index".into()),
                    ("json", "1".into()),
                    ("name_pattern", format!("{}%", prefix.to_lowercase())),
                    ("orderby", "count".into()),
                    ("order", "DESC".into()),
                    ("limit", "10".into()),
                ],
            )
            .await?;
            match &v {
                // Older Gelbooru (0.2) answers in XML: <tag name=".." count=".." type=".."/>.
                Value::String(xml) => {
                    static TAG: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"<tag\b[^>]*>"#).unwrap());
                    let attr = |s: &str, k: &str| {
                        regex::Regex::new(&format!(r#"\b{k}="([^"]*)""#))
                            .ok()
                            .and_then(|r| r.captures(s).map(|c| unescape(&c[1])))
                    };
                    let mut v: Vec<TagSuggestion> = TAG
                        .find_iter(xml)
                        .filter_map(|m| {
                            let s = m.as_str();
                            item(
                                attr(s, "name").as_deref(),
                                attr(s, "count").and_then(|c| c.parse().ok()),
                                attr(s, "type").and_then(|c| c.parse().ok()),
                            )
                        })
                        .collect();
                    v.sort_by(|a, b| b.count.cmp(&a.count));
                    v
                }
                _ => v
                    .get("tag")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|t| item(t.get("name").and_then(Value::as_str), num(t, "count"), num(t, "type")))
                    .collect(),
            }
        }
        Family::Shimmie => {
            // {"tag": count, …}
            let v = get(http, b, acct, &format!("{base}/api/internal/autocomplete"), &[("s", prefix.to_lowercase())]).await?;
            let mut v: Vec<TagSuggestion> = v
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, c)| {
                    let count = c.as_i64().or_else(|| c.get("count").and_then(Value::as_i64));
                    item(Some(k), count, None)
                })
                .collect();
            v.sort_by(|a, b| b.count.cmp(&a.count));
            v
        }
        Family::Sankaku | Family::Rule34us | Family::Rule34xyz | Family::Gelbooru01 => return Ok(None),
    };
    Ok(Some(list))
}

impl Core {
    /// Tags for the last word typed in a booru search: tags of posts stored
    /// here, then the booru's own lookup (the one searched, or the first
    /// booru that's on with one), most posts first.
    pub async fn booru_tag_suggestions(&self, word: &str, only: Option<Booru>, local_only: bool) -> Result<Vec<TagSuggestion>> {
        let neg = word.starts_with('-');
        let prefix = word.trim_start_matches(['-', '~']).trim().to_lowercase();
        // Search options ("rating:", "order:") aren't tags.
        if prefix.chars().count() < 2 || prefix.ends_with(':') {
            return Ok(Vec::new());
        }
        let db = self.db.clone();
        let local_prefix = prefix.clone();
        let local = tauri::async_runtime::spawn_blocking(move || {
            local_tag_suggestions(&db.conn()?, &local_prefix, 10)
        })
        .await
        .map_err(|e| Error::other(e.to_string()))??;
        let settings = self.settings().boorus;
        let b = only.or_else(|| {
            settings
                .active()
                .into_iter()
                .find(|b| !matches!(b.family(), Family::Sankaku | Family::Rule34us | Family::Rule34xyz | Family::Gelbooru01))
        });
        let mut remote = Vec::new();
        // Not asked of a booru behind a browser check: suggestions come from
        // posts seen here (fewer requests, fewer checks).
        if let Some(b) = b.filter(|b| !local_only && !resting(*b) && !crate::booru_check::behind_check(*b)) {
            let key = (b, prefix.clone());
            let hit = TAG_CACHE
                .lock()
                .get(&key)
                .filter(|(at, _)| at.elapsed() < Duration::from_secs(86_400))
                .map(|(_, v)| v.clone());
            remote = match hit {
                Some(v) => v,
                None => match remote_tag_suggestions(&self.http, b, &settings.account(b), &prefix).await {
                    Ok(Some(v)) => {
                        TAG_CACHE.lock().insert(key, (Instant::now(), v.clone()));
                        v
                    }
                    Ok(None) => Vec::new(),
                    Err(e) => {
                        log::info!("{}: tag suggestions: {e}", b.host());
                        Vec::new()
                    }
                },
            };
        }
        // The booru's list first (it knows every tag), then stored ones it
        // didn't name.
        let mut out = remote;
        for t in local {
            if !out.iter().any(|x| x.name == t.name) {
                out.push(t);
            }
        }
        out.truncate(15);
        if neg {
            for t in &mut out {
                t.name.insert(0, '-');
            }
        }
        Ok(out)
    }
}


/// A file URL's extension: its name's, else one carried in the fragment
/// ("#.jpg", for files named without one, as on paheal).
pub fn url_ext(url: &str) -> Option<String> {
    let of = |n: &str| {
        n.rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .filter(|e| !e.is_empty() && e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
    };
    let path = url.split(['?', '#']).next().unwrap_or("");
    of(path.rsplit('/').next().unwrap_or("")).or_else(|| url.split_once('#').and_then(|(_, f)| of(f)))
}
