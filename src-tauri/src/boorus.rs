//! Boorus (issue 22): find downloaded files on image boards by their MD5,
//! keep the booru posts' links and tags, show them, and send them to Hydrus.
//!
//! Four API families, as gallery-dl and the Hydrus downloaders know them:
//! * Danbooru (danbooru.donmai.us, safebooru.donmai.us): `/posts.json`
//! * Gelbooru 0.2 (gelbooru.com, rule34.xxx, safebooru.org): `index.php?page=dapi`
//! * e621 (e621.net, e926.net): `/posts.json`, a descriptive User-Agent
//! * Moebooru (yande.re, konachan.com): `/post.json`
//!
//! Every lookup is paced per booru, and a file Hydrus already has is first
//! looked for among the URLs Hydrus knows for it: a booru post found there
//! isn't asked for again.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use std::sync::LazyLock as Lazy;
use parking_lot::Mutex;
use r2d2_sqlite::rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::Core;
use crate::db::now;
use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Booru {
    Danbooru,
    Safebooru,
    Gelbooru,
    Rule34,
    #[serde(rename = "safebooruorg")]
    SafebooruOrg,
    E621,
    E926,
    Yandere,
    Konachan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Danbooru,
    Gelbooru,
    E621,
    Moebooru,
}

pub const ALL: [Booru; 9] = [
    Booru::Danbooru,
    Booru::Safebooru,
    Booru::Gelbooru,
    Booru::Rule34,
    Booru::SafebooruOrg,
    Booru::E621,
    Booru::E926,
    Booru::Yandere,
    Booru::Konachan,
];

impl Booru {
    pub fn key(self) -> &'static str {
        match self {
            Booru::Danbooru => "danbooru",
            Booru::Safebooru => "safebooru",
            Booru::Gelbooru => "gelbooru",
            Booru::Rule34 => "rule34",
            Booru::SafebooruOrg => "safebooruorg",
            Booru::E621 => "e621",
            Booru::E926 => "e926",
            Booru::Yandere => "yandere",
            Booru::Konachan => "konachan",
        }
    }

    pub fn parse(s: &str) -> Option<Booru> {
        ALL.into_iter().find(|b| b.key() == s)
    }

    pub fn family(self) -> Family {
        match self {
            Booru::Danbooru | Booru::Safebooru => Family::Danbooru,
            Booru::Gelbooru | Booru::Rule34 | Booru::SafebooruOrg => Family::Gelbooru,
            Booru::E621 | Booru::E926 => Family::E621,
            Booru::Yandere | Booru::Konachan => Family::Moebooru,
        }
    }

    pub fn host(self) -> &'static str {
        match self {
            Booru::Danbooru => "danbooru.donmai.us",
            Booru::Safebooru => "safebooru.donmai.us",
            Booru::Gelbooru => "gelbooru.com",
            Booru::Rule34 => "rule34.xxx",
            Booru::SafebooruOrg => "safebooru.org",
            Booru::E621 => "e621.net",
            Booru::E926 => "e926.net",
            Booru::Yandere => "yande.re",
            Booru::Konachan => "konachan.com",
        }
    }

    fn api_base(self) -> String {
        match self {
            // rule34.xxx serves its API from its own host.
            Booru::Rule34 => "https://api.rule34.xxx".into(),
            b => format!("https://{}", b.host()),
        }
    }

    /// The booru's page for one of its posts.
    pub fn post_url(self, id: &str) -> String {
        match self.family() {
            Family::Danbooru | Family::E621 => format!("https://{}/posts/{id}", self.host()),
            Family::Gelbooru => format!("https://{}/index.php?page=post&s=view&id={id}", self.host()),
            Family::Moebooru => format!("https://{}/post/show/{id}", self.host()),
        }
    }

    /// Time between two requests (their published limits, with room).
    fn pace(self) -> Duration {
        match self.family() {
            Family::Danbooru => Duration::from_millis(1000),
            Family::Gelbooru => Duration::from_millis(1500),
            Family::E621 => Duration::from_millis(1100),
            Family::Moebooru => Duration::from_millis(2000),
        }
    }

    /// Whether the API answers at all without an account.
    pub fn needs_account(self) -> bool {
        matches!(self, Booru::Gelbooru | Booru::Rule34)
    }

    /// The booru post a URL points at, if it's one of these boorus'.
    pub fn from_post_url(url: &str) -> Option<(Booru, String)> {
        let u = url::Url::parse(url).ok()?;
        let host = u.host_str()?.trim_start_matches("www.");
        let b = ALL.into_iter().find(|b| b.host() == host)?;
        let id = match b.family() {
            Family::Danbooru | Family::E621 => {
                let mut seg = u.path_segments()?;
                (seg.next()? == "posts").then_some(())?;
                seg.next()?.to_string()
            }
            Family::Gelbooru => u.query_pairs().find(|(k, _)| k == "id")?.1.into_owned(),
            Family::Moebooru => {
                let mut seg = u.path_segments()?;
                (seg.next()? == "post" && seg.next()? == "show").then_some(())?;
                seg.next()?.to_string()
            }
        };
        (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then_some((b, id))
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
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct BooruSettings {
    /// Look up downloaded files on the boorus that are on, in the background.
    pub lookup: bool,
    /// Add the booru posts' links and tags to the files in Hydrus.
    pub send_to_hydrus: bool,
    /// Per booru (by key): on/off and the account.
    pub sites: BTreeMap<String, BooruAccount>,
}

impl Default for BooruSettings {
    fn default() -> Self {
        BooruSettings {
            lookup: false,
            send_to_hydrus: false,
            sites: BTreeMap::new(),
        }
    }
}

impl BooruSettings {
    pub fn account(&self, b: Booru) -> BooruAccount {
        self.sites.get(b.key()).cloned().unwrap_or_default()
    }

    /// The boorus that are on (and have the account they need).
    pub fn active(&self) -> Vec<Booru> {
        ALL.into_iter()
            .filter(|&b| {
                let a = self.account(b);
                a.enabled && (!b.needs_account() || (!a.user.is_empty() && !a.api_key.is_empty()))
            })
            .collect()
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

fn words<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a str> {
    v.get(key).and_then(Value::as_str).unwrap_or("").split_whitespace()
}

fn rating(r: &str) -> Option<String> {
    let r = match r {
        "g" | "general" => "general",
        "s" if false => "",
        "s" | "safe" => "safe",
        "sensitive" => "sensitive",
        "q" | "questionable" => "questionable",
        "e" | "explicit" => "explicit",
        _ => return None,
    };
    Some(format!("rating:{r}"))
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

/// Danbooru: `[{id, md5, tag_string_artist, …, rating, source, file_url}]`.
fn parse_danbooru(b: Booru, v: &Value) -> Option<BooruPost> {
    let p = v.as_array().and_then(|a| a.first()).unwrap_or(v);
    let id = id_of(p)?;
    let mut tags: Vec<String> = Vec::new();
    for (key, ns) in [
        ("tag_string_artist", "creator"),
        ("tag_string_copyright", "series"),
        ("tag_string_character", "character"),
        ("tag_string_meta", "meta"),
        ("tag_string_general", ""),
    ] {
        tags.extend(words(p, key).map(|t| tag(ns, t)));
    }
    tags.extend(text(p, "rating").and_then(|r| rating(&r)));
    Some(BooruPost {
        booru: b,
        url: b.post_url(&id),
        id,
        md5: text(p, "md5"),
        tags,
        sources: sources_of(text(p, "source")),
        file_url: text(p, "file_url"),
        width: int(p, "image_width"),
        height: int(p, "image_height"),
        via_hydrus: false,
    })
}

/// Gelbooru 0.2: `{"post": [...]}` (gelbooru.com) or `[...]` (rule34.xxx,
/// safebooru.org); an empty answer when nothing matches.
fn parse_gelbooru(b: Booru, v: &Value, kinds: &HashMap<String, i64>) -> Option<BooruPost> {
    let list = v.get("post").unwrap_or(v);
    let p = list.as_array().and_then(|a| a.first()).or_else(|| list.is_object().then_some(list))?;
    let id = id_of(p)?;
    let mut tags: Vec<String> = words(p, "tags")
        .map(|t| tag(gelbooru_ns(kinds.get(t)), t))
        .collect();
    tags.extend(text(p, "rating").and_then(|r| rating(&r)));
    Some(BooruPost {
        booru: b,
        url: b.post_url(&id),
        id,
        md5: text(p, "md5").or_else(|| text(p, "hash")),
        tags,
        sources: sources_of(text(p, "source")),
        file_url: text(p, "file_url"),
        width: int(p, "width"),
        height: int(p, "height"),
        via_hydrus: false,
    })
}

/// e621: `{"posts": [{id, file: {md5, url, width, height}, tags: {artist: [], …}}]}`,
/// or the newer `[{id, files: {meta: {md5}, original: {url, width, height}}, tags: [..]}]`
/// whose flat tags get their kinds from the tag API.
fn parse_e621(b: Booru, v: &Value, kinds: &HashMap<String, i64>) -> Option<BooruPost> {
    let p = v
        .get("posts")
        .unwrap_or(v)
        .as_array()
        .and_then(|a| a.first())
        .or_else(|| v.get("post"))
        .or_else(|| v.is_object().then_some(v).filter(|o| o.get("id").is_some()))?;
    let id = id_of(p)?;
    let t = p.get("tags");
    let mut tags = Vec::new();
    if let Some(flat) = t.and_then(Value::as_array) {
        tags.extend(flat.iter().filter_map(Value::as_str).map(|x| {
            let ns = match kinds.get(x) {
                Some(1) => "creator",
                Some(3) => "series",
                Some(4) => "character",
                Some(5) => "species",
                Some(7) => "meta",
                Some(8) => "lore",
                _ => "",
            };
            tag(ns, x)
        }));
    } else {
        for (key, ns) in [
            ("artist", "creator"),
            ("copyright", "series"),
            ("character", "character"),
            ("species", "species"),
            ("meta", "meta"),
            ("lore", "lore"),
            ("general", ""),
        ] {
            let list = t.and_then(|t| t.get(key)).and_then(Value::as_array);
            tags.extend(list.into_iter().flatten().filter_map(Value::as_str).map(|x| tag(ns, x)));
        }
    }
    tags.extend(text(p, "rating").and_then(|r| rating(&r)));
    let files = p.get("files");
    let file = p.get("file").or_else(|| files.and_then(|f| f.get("original")));
    let md5 = p
        .get("file")
        .and_then(|f| text(f, "md5"))
        .or_else(|| files.and_then(|f| f.get("meta")).and_then(|m| text(m, "md5")));
    Some(BooruPost {
        booru: b,
        url: b.post_url(&id),
        id,
        md5,
        tags,
        sources: p
            .get("sources")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default(),
        file_url: file.and_then(|f| text(f, "url")),
        width: file.and_then(|f| int(f, "width")),
        height: file.and_then(|f| int(f, "height")),
        via_hydrus: false,
    })
}

/// Moebooru: `[{id, md5, tags, rating, source, file_url, width, height}]`.
fn parse_moebooru(b: Booru, v: &Value, kinds: &HashMap<String, i64>) -> Option<BooruPost> {
    let p = v.as_array().and_then(|a| a.first())?;
    let id = id_of(p)?;
    let mut tags: Vec<String> = words(p, "tags").map(|t| tag(gelbooru_ns(kinds.get(t)), t)).collect();
    tags.extend(text(p, "rating").and_then(|r| rating(&r)));
    Some(BooruPost {
        booru: b,
        url: b.post_url(&id),
        id,
        md5: text(p, "md5"),
        tags,
        sources: sources_of(text(p, "source")),
        file_url: text(p, "file_url"),
        width: int(p, "width"),
        height: int(p, "height"),
        via_hydrus: false,
    })
}

/// When each booru may be asked next, and until when it's resting (rate
/// limited or refusing the account).
static NEXT: Lazy<Mutex<HashMap<Booru, Instant>>> = Lazy::new(Default::default);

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

fn rest(b: Booru, d: Duration) {
    NEXT.lock().insert(b, Instant::now() + d);
}

/// Whether a booru is resting longer than its pace.
fn resting(b: Booru) -> bool {
    NEXT.lock().get(&b).is_some_and(|at| *at > Instant::now() + Duration::from_secs(5))
}

fn user_agent(b: Booru, acct: &BooruAccount) -> String {
    let v = env!("CARGO_PKG_VERSION");
    if b.family() == Family::E621 && !acct.user.is_empty() {
        format!("StashDDL/{v} (by {} on e621)", acct.user)
    } else {
        format!("StashDDL/{v} (https://github.com/CuddleBear92/StashDDL)")
    }
}

async fn get(http: &crate::http::Http, b: Booru, acct: &BooruAccount, url: &str, query: &[(&str, String)]) -> Result<Value> {
    turn(b).await;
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
            Family::Moebooru => {}
        }
    }
    let res = req
        .query(&q)
        .header(reqwest::header::USER_AGENT, user_agent(b, acct))
        .header(
            reqwest::header::ACCEPT,
            if url.contains(".json") || url.ends_with("index.php") { "application/json" } else { "text/html" },
        )
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| Error::Unreachable(format!("{}: {e}", b.host())))?;
    let status = res.status().as_u16();
    let body = res.text().await.unwrap_or_default();
    match status {
        200..=299 => {}
        429 | 503 => {
            rest(b, Duration::from_secs(10 * 60));
            return Err(Error::other(format!("{} is rate limiting: resting 10 minutes", b.host())));
        }
        401 | 403 => {
            rest(b, Duration::from_secs(60 * 60));
            return Err(Error::Unauthorized(format!(
                "{} refused the request ({status}): check the account in Settings → Boorus",
                b.host()
            )));
        }
        _ => {
            return Err(Error::other(format!(
                "{} answered {status}: {}",
                b.host(),
                body.chars().take(200).collect::<String>()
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

/// Gelbooru's tag kinds: 1 artist, 3 copyright, 4 character, 5 meta.
fn gelbooru_ns(kind: Option<&i64>) -> &'static str {
    match kind {
        Some(1) => "creator",
        Some(3) => "series",
        Some(4) => "character",
        Some(5) => "meta",
        _ => "",
    }
}

/// The tags' kinds from a post page's tag list (`<li class="tag-type-artist">
/// … <a href="…tags=name">`), as Gelbooru's numbers.
fn html_tag_kinds(html: &str) -> HashMap<String, i64> {
    static LI: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r#"class="tag-type-(\w+)[^"]*"[\s\S]*?[?&;]tags=([^"&]+)""#).unwrap());
    let mut out = HashMap::new();
    for c in LI.captures_iter(html) {
        let kind = match &c[1] {
            "artist" | "circle" => 1,
            "copyright" => 3,
            "character" => 4,
            "metadata" | "meta" | "faults" => 5,
            _ => 0,
        };
        let name = urlencoding::decode(&c[2].replace('+', " ")).map(|n| n.into_owned()).unwrap_or_else(|_| c[2].to_string());
        out.insert(name.replace("&amp;", "&").replace("&#039;", "'").replace("&quot;", "\""), kind);
    }
    out
}

async fn page_tag_kinds(http: &crate::http::Http, b: Booru, acct: &BooruAccount, url: &str) -> HashMap<String, i64> {
    match get(http, b, acct, url, &[]).await {
        Ok(Value::String(html)) => html_tag_kinds(&html),
        _ => HashMap::new(),
    }
}

/// `<tag type="1" name="x" …/>` from a Gelbooru tag API's XML answer.
fn xml_tag_kinds(xml: &str) -> HashMap<String, i64> {
    static TAG: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r"<tag\s[^>]*>").unwrap());
    static ATTR: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r#"(\w+)="([^"]*)""#).unwrap());
    let mut out = HashMap::new();
    for t in TAG.find_iter(xml) {
        let (mut name, mut kind) = (None, None);
        for c in ATTR.captures_iter(t.as_str()) {
            match &c[1] {
                "name" => name = Some(c[2].replace("&amp;", "&").replace("&quot;", "\"").replace("&#039;", "'").replace("&lt;", "<").replace("&gt;", ">")),
                "type" => kind = c[2].parse().ok(),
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
    Ok(match b.family() {
        Family::Danbooru => {
            let v = get(http, b, acct, &format!("{base}/posts.json"), &[("tags", format!("md5:{md5}")), ("limit", "1".into())]).await?;
            parse_danbooru(b, &v)
        }
        Family::E621 => {
            let v = get(http, b, acct, &format!("{base}/posts.json"), &[("tags", format!("md5:{md5}")), ("limit", "1".into())]).await?;
            let Some(found) = parse_e621(b, &v, &HashMap::new()) else {
                return Ok(None);
            };
            // Newer answers list the tags flat; their kinds come from the tag API.
            let p = v.get("posts").unwrap_or(&v).as_array().and_then(|a| a.first()).cloned().unwrap_or(Value::Null);
            let flat: Vec<String> = p
                .get("tags")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let mut kinds = HashMap::new();
            for chunk in flat.chunks(100) {
                let q = [("search[name]", chunk.join(",")), ("limit", "320".to_string())];
                let Ok(t) = get(http, b, acct, &format!("{base}/tags.json"), &q).await else { break };
                for x in t.as_array().into_iter().flatten() {
                    if let (Some(n), Some(k)) = (text(x, "name"), int(x, "category")) {
                        kinds.insert(n, k);
                    }
                }
            }
            if kinds.is_empty() {
                Some(found)
            } else {
                parse_e621(b, &v, &kinds)
            }
        }
        Family::Moebooru => {
            let v = get(http, b, acct, &format!("{base}/post.json"), &[("tags", format!("md5:{md5}")), ("limit", "1".into())]).await?;
            let Some(found) = parse_moebooru(b, &v, &HashMap::new()) else {
                return Ok(None);
            };
            // The API leaves out the tags' kinds; the post page has them.
            let kinds = page_tag_kinds(http, b, acct, &found.url).await;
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
            q.push(("tags", format!("md5:{md5}")));
            q.push(("limit", "1".into()));
            let v = get(http, b, acct, &format!("{base}/index.php"), &q).await?;
            let Some(found) = parse_gelbooru(b, &v, &HashMap::new()) else {
                return Ok(None);
            };
            // The tags' kinds (artist, character, …) come from the tag API.
            let names: Vec<String> = words(
                v.get("post").unwrap_or(&v).as_array().and_then(|a| a.first()).unwrap_or(&Value::Null),
                "tags",
            )
            .map(str::to_string)
            .collect();
            let mut kinds = HashMap::new();
            if !names.is_empty() {
                let mut q = dapi("tag");
                q.push(("names", names.join(" ")));
                q.push(("limit", names.len().to_string()));
                if let Ok(t) = get(http, b, acct, &format!("{base}/index.php"), &q).await {
                    for x in t.get("tag").and_then(Value::as_array).into_iter().flatten() {
                        if let (Some(n), Some(k)) = (text(x, "name"), int(x, "type")) {
                            kinds.insert(n, k);
                        }
                    }
                    // Some (safebooru.org) answer the tag API in XML only.
                    if let Some(xml) = t.as_str() {
                        kinds.extend(xml_tag_kinds(xml));
                    }
                }
            }
            // safebooru.org ignores the names asked for: read the post page.
            if !names.iter().any(|n| kinds.contains_key(n)) {
                kinds = page_tag_kinds(http, b, acct, &found.url).await;
            }
            if kinds.is_empty() {
                Some(found)
            } else {
                parse_gelbooru(b, &v, &kinds)
            }
        }
    })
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

impl Core {
    fn save_booru_post(&self, conn: &crate::db::Conn, p: &BooruPost) -> Result<()> {
        conn.execute(
            "INSERT INTO booru_posts (booru, post_id, md5, url, tags, sources, file_url, width, height, via_hydrus, fetched_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(booru, post_id) DO UPDATE SET
               md5 = COALESCE(excluded.md5, md5), url = excluded.url,
               tags = CASE WHEN excluded.via_hydrus THEN tags ELSE excluded.tags END,
               sources = CASE WHEN excluded.via_hydrus THEN sources ELSE excluded.sources END,
               file_url = COALESCE(excluded.file_url, file_url), width = COALESCE(excluded.width, width),
               height = COALESCE(excluded.height, height),
               via_hydrus = via_hydrus AND excluded.via_hydrus, fetched_at = excluded.fetched_at",
            params![
                p.booru.key(),
                p.id,
                p.md5,
                p.url,
                serde_json::to_string(&p.tags)?,
                serde_json::to_string(&p.sources)?,
                p.file_url,
                p.width,
                p.height,
                p.via_hydrus,
                now()
            ],
        )?;
        Ok(())
    }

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
                    let Ok(api) = crate::hydrus::Api::new(client) else { continue };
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
        let mut out: HashMap<String, Vec<(Booru, String)>> = HashMap::new();
        if sha256s.is_empty() {
            return out;
        }
        for client in self.settings().hydrus.clients.iter().filter(|c| c.enabled) {
            let Ok(api) = crate::hydrus::Api::new(client) else { continue };
            let Ok(urls) = api.known_urls(sha256s).await else { continue };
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
        out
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
                // Hydrus knows the booru post already: no need to ask.
                if let Some((_, id)) = known.iter().find(|(k, _)| *k == b) {
                    let p = BooruPost {
                        booru: b,
                        url: b.post_url(id),
                        id: id.clone(),
                        md5: Some(md5.clone()),
                        tags: vec![],
                        sources: vec![],
                        file_url: None,
                        width: None,
                        height: None,
                        via_hydrus: true,
                    };
                    self.save_booru_post(&self.db.conn()?, &p)?;
                    self.save_check(&md5, b, Some(id), "hydrus")?;
                    found += 1;
                    continue;
                }
                if resting(b) {
                    continue;
                }
                match lookup_md5(&self.http, b, &settings.account(b), &md5).await {
                    Ok(Some(p)) => {
                        self.save_booru_post(&self.db.conn()?, &p)?;
                        self.save_check(&md5, b, Some(&p.id), "api")?;
                        log::info!("{} has {} as post {}", b.host(), c.dest, p.id);
                        found += 1;
                        if settings.send_to_hydrus {
                            if let Some(sha) = &c.sha256 {
                                self.send_booru_to_hydrus(sha, &p).await;
                            }
                        }
                    }
                    Ok(None) => self.save_check(&md5, b, None, "api")?,
                    Err(e) => log::info!("booru lookup on {}: {e}", b.host()),
                }
            }
        }
        Ok(found)
    }

    /// Give a file in Hydrus the booru post's link and tags.
    async fn send_booru_to_hydrus(&self, sha256: &str, p: &BooruPost) {
        for client in self.settings().hydrus.clients.iter().filter(|c| c.enabled) {
            let Ok(api) = crate::hydrus::Api::new(client) else { continue };
            let has = api
                .file_states(&[sha256.to_string()])
                .await
                .map(|s| s.iter().any(|f| f.state == "present"))
                .unwrap_or(false);
            if !has {
                continue;
            }
            if let Err(e) = api.associate_urls(sha256, &[p.url.clone()]).await {
                log::info!("booru link to {}: {e}", client.name);
            }
            if !p.tags.is_empty() {
                let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
                by.insert(crate::hydrus_push::tag_service_of(self, client), p.tags.clone());
                if let Err(e) = api.add_tags(sha256, &by).await {
                    log::info!("booru tags to {}: {e}", client.name);
                }
            }
        }
    }

    /// Look up a post's downloaded files now (the post page's button).
    pub async fn booru_lookup_post(self: &Arc<Self>, site: crate::sites::SiteId, service: &str, creator_id: &str, post_id: &str) -> Result<usize> {
        let settings = self.settings().boorus;
        let active = settings.active();
        if active.is_empty() {
            return Err(Error::other("No booru is on: turn some on in Settings → Boorus"));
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

    /// What the boorus have of a post's downloaded files.
    pub fn post_boorus(&self, site: crate::sites::SiteId, service: &str, creator_id: &str, post_id: &str) -> Result<Vec<FileBoorus>> {
        let conn = self.db.conn()?;
        let files: Vec<(i64, String, Option<String>)> = conn
            .prepare(
                "SELECT id, url, md5 FROM library_files
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
            )?
            .query_map(params![site.as_str(), service, creator_id, post_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let mut checks = conn.prepare_cached(
            "SELECT c.booru, c.post_id, p.url, p.tags, p.sources, p.file_url, p.width, p.height, p.via_hydrus
             FROM booru_checks c LEFT JOIN booru_posts p ON p.booru = c.booru AND p.post_id = c.post_id
             WHERE c.md5 = ?1",
        )?;
        let mut out = Vec::new();
        for (library_id, url, md5) in files {
            let mut posts = Vec::new();
            let mut not_found = Vec::new();
            if let Some(m) = &md5 {
                let rows = checks.query_map([m.to_ascii_lowercase()], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                        r.get::<_, Option<i64>>(7)?,
                        r.get::<_, Option<bool>>(8)?,
                    ))
                })?;
                for row in rows.flatten() {
                    let Some(b) = Booru::parse(&row.0) else { continue };
                    match row.1 {
                        Some(id) => posts.push(BooruPost {
                            booru: b,
                            url: row.2.unwrap_or_else(|| b.post_url(&id)),
                            id,
                            md5: md5.clone(),
                            tags: row.3.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default(),
                            sources: row.4.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default(),
                            file_url: row.5,
                            width: row.6,
                            height: row.7,
                            via_hydrus: row.8.unwrap_or(false),
                        }),
                        None => not_found.push(b),
                    }
                }
            }
            posts.sort_by_key(|p| ALL.iter().position(|b| *b == p.booru));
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
        let active = self.settings().boorus.active();
        let waiting = self.booru_candidates(&active, 100_000).map(|v| v.len() as i64).unwrap_or(0);
        Ok(BooruStats {
            checked,
            found,
            per_booru: per,
            waiting,
            resting: ALL.into_iter().filter(|b| resting(*b)).collect(),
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
            let s = core.settings().boorus;
            let mut more = false;
            if s.lookup {
                let active = s.active();
                match core.booru_candidates(&active, 25) {
                    Ok(files) if !files.is_empty() => {
                        more = files.len() == 25;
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
            let wait = if more && !ALL.iter().all(|b| resting(*b)) { 5 } else { 30 * 60 };
            let _ = tokio::time::timeout(Duration::from_secs(wait), WAKE.notified()).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn post_urls_are_recognized() {
        assert_eq!(Booru::from_post_url("https://danbooru.donmai.us/posts/123?q=x"), Some((Booru::Danbooru, "123".into())));
        assert_eq!(Booru::from_post_url("https://gelbooru.com/index.php?page=post&s=view&id=55"), Some((Booru::Gelbooru, "55".into())));
        assert_eq!(Booru::from_post_url("https://rule34.xxx/index.php?page=post&s=view&id=9"), Some((Booru::Rule34, "9".into())));
        assert_eq!(Booru::from_post_url("https://e621.net/posts/77"), Some((Booru::E621, "77".into())));
        assert_eq!(Booru::from_post_url("https://yande.re/post/show/42"), Some((Booru::Yandere, "42".into())));
        assert_eq!(Booru::from_post_url("https://danbooru.donmai.us/posts?tags=x"), None);
        assert_eq!(Booru::from_post_url("https://kemono.cr/patreon/user/1/post/2"), None);
        for b in ALL {
            assert_eq!(Booru::from_post_url(&b.post_url("31")), Some((b, "31".into())));
        }
    }

    #[test]
    fn answers_become_posts() {
        let d = parse_danbooru(
            Booru::Danbooru,
            &json!([{"id": 5, "md5": "ab", "tag_string_artist": "some_artist", "tag_string_character": "a_b",
                     "tag_string_copyright": "series_x", "tag_string_general": "1girl long_hair", "tag_string_meta": "highres",
                     "rating": "q", "source": "https://patreon.com/posts/1", "file_url": "https://cdn/x.png",
                     "image_width": 100, "image_height": 50}]),
        )
        .unwrap();
        assert_eq!(d.url, "https://danbooru.donmai.us/posts/5");
        assert_eq!(
            d.tags,
            vec!["creator:some artist", "series:series x", "character:a b", "meta:highres", "1girl", "long hair", "rating:questionable"]
        );
        assert!(parse_danbooru(Booru::Danbooru, &json!([])).is_none());

        let mut kinds = HashMap::new();
        kinds.insert("the_artist".to_string(), 1);
        let g = parse_gelbooru(
            Booru::Gelbooru,
            &json!({"@attributes": {"count": 1}, "post": [{"id": 9, "md5": "ab", "tags": "the_artist cat", "rating": "general", "source": ""}]}),
            &kinds,
        )
        .unwrap();
        assert_eq!(g.tags, vec!["creator:the artist", "cat", "rating:general"]);
        assert!(parse_gelbooru(Booru::Gelbooru, &json!({"@attributes": {"count": 0}}), &kinds).is_none());
        let r = parse_gelbooru(Booru::Rule34, &json!([{"id": "3", "hash": "cd", "tags": " x y ", "rating": "explicit"}]), &kinds).unwrap();
        assert_eq!((r.id.as_str(), r.md5.as_deref()), ("3", Some("cd")));
        assert!(parse_gelbooru(Booru::Rule34, &Value::Null, &kinds).is_none());

        let e = parse_e621(
            Booru::E621,
            &json!({"posts": [{"id": 1, "file": {"md5": "ef", "url": "https://u", "width": 1, "height": 2},
                    "tags": {"artist": ["an_artist"], "species": ["fox"], "general": ["solo"]}, "rating": "s", "sources": ["https://x"]}]}),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(e.tags, vec!["creator:an artist", "species:fox", "solo", "rating:safe"]);
        assert!(parse_e621(Booru::E621, &json!({"posts": []}), &HashMap::new()).is_none());
        let kinds = HashMap::from([("an_artist".to_string(), 1), ("fox".to_string(), 5)]);
        let n = parse_e621(
            Booru::E621,
            &json!([{"id": 2, "files": {"meta": {"md5": "ab"}, "original": {"url": "https://o", "width": 3, "height": 4}},
                    "tags": ["an_artist", "fox", "solo"], "rating": "e"}]),
            &kinds,
        )
        .unwrap();
        assert_eq!(n.tags, vec!["creator:an artist", "species:fox", "solo", "rating:explicit"]);
        assert_eq!((n.md5.as_deref(), n.width), (Some("ab"), Some(3)));

        let x = xml_tag_kinds(r#"<tags><tag type="1" count="1" name="shin_inoh" id="437"/><tag type="4" name="a&amp;b"/></tags>"#);
        assert_eq!((x["shin_inoh"], x["a&b"]), (1, 4));

        let m = parse_moebooru(Booru::Yandere, &json!([{"id": 8, "md5": "aa", "tags": "a b", "rating": "s"}]), &HashMap::new()).unwrap();
        let h = html_tag_kinds(
            r#"<li class="tag-type-artist"><a href="/artist/show?name=a">?</a> <a href="/post?tags=a_%28x%29">a (x)</a></li>
               <li class="tag-type-copyright tag"><a href="index.php?page=wiki&s=list&search=z">?</a>
               <a href="index.php?page=post&amp;s=list&amp;tags=z">z</a></li><li class="tag-type-general"><a href="/post?tags=b">b</a>"#,
        );
        assert_eq!((h["a_(x)"], h["z"], h["b"]), (1, 3, 0));
        assert_eq!(m.url, "https://yande.re/post/show/8");
    }

    #[test]
    fn only_media_files_are_looked_up() {
        assert!(is_media("a.PNG") && is_media("b.webm"));
        assert!(!is_media("c.zip") && !is_media("d.psd") && !is_media("noext"));
    }
}
