//! Kemono API adapter (kemono.cr, coomer.st).
//!
//! Endpoints (all under {base}/api/v1, `Accept: text/css` required):
//!   GET  /creators                               full creator list (~MBs)
//!   GET  /{service}/user/{id}/profile
//!   GET  /{service}/user/{id}/posts?o=N[&q=]      50 per page, array
//!   GET  /{service}/user/{id}/post/{post_id}      {post, attachments, previews, videos}
//!   GET  /posts?o=N[&q=]                          {count, true_count, posts}
//!   POST /authentication/login {username,password} -> `session` cookie
//!   GET  /account/favorites?type=artist|post
//!   POST/DELETE /favorites/creator/{service}/{id}
//! Files: {base}/data{path} (302 to an nX. file server).
//! Thumbnails: https://img.{host}/thumbnail/data{path}

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use std::time::Duration;

use reqwest::Method;
use serde_json::{json, Value};

use super::{
    i, junk_tag, s, ts, Creator, MediaFile, MediaKind, Page, Post, PostQuery, SiteId, TagCount,
};
use crate::error::{Error, Result};
use crate::http::Http;

pub const PAGE_SIZE: i64 = 50;

fn api(http: &Http, site: SiteId, path: &str) -> String {
    format!("{}/api/v1{}", http.base(site), path)
}

/// A creator's other accounts as the site lists them ("Linked accounts":
/// the same person on another platform, added by the community):
/// GET /api/v1/{service}/user/{id}/links -> [{id, name, service}].
/// (service, id, name) each.
pub async fn linked_accounts(
    http: &Http,
    site: SiteId,
    service: &str,
    creator_id: &str,
) -> Result<Vec<(String, String, String)>> {
    let url = api(http, site, &format!("/{}/user/{}/links", enc(service), enc(creator_id)));
    let v = http.get_json(site, &url, Some(Duration::from_secs(3600))).await?;
    Ok(v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    let id = s(x, "id")?;
                    let svc = s(x, "service")?;
                    Some((svc, id, s(x, "name").unwrap_or_default()))
                })
                .collect()
        })
        .unwrap_or_default())
}

/// The archive password the site keeps for a file (Kemono/Coomer's file
/// API: `{"file": {...}, "password": "..."}`), if it knows one.
pub async fn archive_password(http: &Http, site: SiteId, sha256: &str) -> Result<Option<String>> {
    let url = api(http, site, &format!("/file/{}", enc(sha256)));
    let v = http
        .get_json(site, &url, Some(Duration::from_secs(24 * 3600)))
        .await?;
    Ok(s(&v, "password")
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty()))
}

/// Archive passwords users entered on Pawchive's website for a post's
/// files (sha256 -> password). The API doesn't have them; the post page
/// lists each archive as `<li data-archive="<sha>" data-archive-password="…">`.
pub async fn page_archive_passwords(
    http: &Http,
    site: SiteId,
    service: &str,
    creator_id: &str,
    post_id: &str,
) -> Result<HashMap<String, String>> {
    let url = format!(
        "{}/{}/user/{}/post/{}",
        http.base(site),
        enc(service),
        enc(creator_id),
        enc(post_id)
    );
    // Short cache: passwords get added on the site after the fact.
    let html = http.get_text(site, &url, Duration::from_secs(600)).await?;
    Ok(parse_archive_passwords(&html))
}

pub(crate) fn parse_archive_passwords(html: &str) -> HashMap<String, String> {
    static LI: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"<li\b[^>]*\bdata-archive="[^"]*"[^>]*>"#).unwrap());
    static HASH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\bdata-archive="([0-9a-fA-F]{64})""#).unwrap());
    static PW: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\bdata-archive-password="([^"]*)""#).unwrap());
    let mut out = HashMap::new();
    for tag in LI.find_iter(html) {
        let tag = tag.as_str();
        let (Some(h), Some(p)) = (HASH.captures(tag), PW.captures(tag)) else {
            continue;
        };
        let pw = p[1]
            .replace("&quot;", "\"")
            .replace("&#34;", "\"")
            .replace("&#39;", "'")
            .replace("&#x27;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&");
        if !pw.trim().is_empty() {
            out.insert(h[1].to_ascii_lowercase(), pw);
        }
    }
    out
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

fn icon_base(http: &Http, site: SiteId) -> String {
    if site.icons_on_img_host() {
        format!("https://img.{}", http.host(site))
    } else {
        http.base(site)
    }
}

pub fn avatar_url(http: &Http, site: SiteId, service: &str, id: &str) -> String {
    format!("{}/icons/{}/{}", icon_base(http, site), service, enc(id))
}

pub fn banner_url(http: &Http, site: SiteId, service: &str, id: &str) -> String {
    format!("{}/banners/{}/{}", icon_base(http, site), service, enc(id))
}

fn parse_creator(http: &Http, site: SiteId, v: &Value) -> Option<Creator> {
    let id = s(v, "id")?;
    let service = s(v, "service")?;
    Some(Creator {
        avatar_url: Some(avatar_url(http, site, &service, &id)),
        banner_url: Some(banner_url(http, site, &service, &id)),
        name: s(v, "name").unwrap_or_else(|| id.clone()),
        // `name` is the display name; `public_id` is only a URL slug.
        display_name: None,
        avatar_thumbhash: None,
        indexed: ts(v, "indexed"),
        updated: ts(v, "updated"),
        favorited: i(v, "favorited").unwrap_or(0),
        post_count: i(v, "post_count"),
        site,
        service,
        id,
    })
}

pub(crate) fn sha_from_path(path: &str) -> Option<String> {
    // Files are stored under their sha256: /ab/cd/<sha256>.<ext>
    let stem = path
        .rsplit('/')
        .next()
        .unwrap_or("")
        .split('.')
        .next()
        .unwrap_or("");
    (stem.len() == 64 && stem.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| stem.to_ascii_lowercase())
}

/// Thumbnail for a stored file. Detail paths on Pawchive carry a storage
/// prefix ("/212/39/<sha>") that the thumbnail server doesn't use, so build it
/// from the hash when possible.
fn thumb_for(http: &Http, site: SiteId, path: &str) -> String {
    match sha_from_path(path) {
        Some(sha) => {
            let ext = path.rsplit('.').next().unwrap_or("jpg");
            format!(
                "https://img.{}/thumbnail/data/{}/{}/{}.{}",
                http.host(site),
                &sha[..2],
                &sha[2..4],
                sha,
                ext
            )
        }
        None => format!("https://img.{}/thumbnail/data{}", http.host(site), path),
    }
}

fn parse_file(http: &Http, site: SiteId, f: &Value) -> Option<MediaFile> {
    // Preview-only entries are just a preview image, not the real file.
    if f.get("preview_only")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return None;
    }
    // Deferred files (Pawchive) have no stored copy; the post detail gives a
    // signed, expiring download link instead.
    if f.get("deferred").and_then(|v| v.as_bool()).unwrap_or(false) {
        // Called `temp_url` since December 2026 (with `temp_expires`).
        let url = s(f, "temp_url").or_else(|| s(f, "temp_download_url"))?;
        let name = s(f, "name").unwrap_or_else(|| "file".into());
        return Some(MediaFile {
            preview_only: false,
            alternates: vec![],
            kind: MediaKind::from_name(&name),
            url,
            name,
            thumb_url: None,
            thumbhash: None,
            sha256: None,
            md5: None,
            uploaded: None,
            size: None,
            width: None,
            height: None,
            duration_ms: None,
        });
    }
    let path = s(f, "path")?;
    let name =
        s(f, "name").unwrap_or_else(|| path.rsplit('/').next().unwrap_or("file").to_string());
    let kind = MediaKind::from_name(&name).max_with(MediaKind::from_name(&path));
    let sha256 = sha_from_path(&path);
    let thumb_url = (kind == MediaKind::Image).then(|| thumb_for(http, site, &path));
    // The detail endpoint names the file server; otherwise go through
    // {base}/data, which redirects to one (Kemono/Coomer).
    let server = s(f, "server")
        .map(|sv| sv.trim_end_matches('/').to_string())
        .unwrap_or_else(|| http.base(site));
    Some(MediaFile {
        preview_only: false,
        alternates: vec![],
        url: format!("{}/data{}?f={}", server, path, enc(&name)),
        name,
        kind,
        thumb_url,
        thumbhash: None,
        sha256,
        md5: None,
        uploaded: None,
        size: None,
        width: None,
        height: None,
        duration_ms: None,
    })
}

impl MediaKind {
    /// Prefer a known kind when the display name has no useful extension.
    fn max_with(self, other: MediaKind) -> MediaKind {
        if self == MediaKind::Other {
            other
        } else {
            self
        }
    }
}

static INLINE_IMG: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r#"(?i)<img\b[^>]*?\bsrc\s*=\s*["'](?:https?://[^/"']+)?(/inline/[^"']+|/[0-9a-f]{2}/[0-9a-f]{2}/[0-9a-f]{64}\.[a-z0-9]+)["']"#,
    )
    .unwrap()
});

fn parse_post(http: &Http, site: SiteId, v: &Value, is_detail: bool) -> Option<Post> {
    let id = s(v, "id")?;
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    let candidates = std::iter::once(v.get("file")).chain(
        v.get("attachments")
            .and_then(|a| a.as_array())
            .into_iter()
            .flatten()
            .map(Some),
    );
    for f in candidates.flatten() {
        if let Some(mf) = parse_file(http, site, f) {
            if seen.insert(mf.url.clone()) {
                files.push(mf);
            }
        }
    }
    let html = s(v, "content");
    // Images placed in the post text: Kemono and Coomer keep them only in
    // the HTML (`<img src="/ab/cd/<sha256>.png">` or `/inline/...`).
    if let Some(h) = &html {
        let mut known: HashSet<String> = files.iter().filter_map(|f| f.sha256.clone()).collect();
        for c in INLINE_IMG.captures_iter(h) {
            if let Some(mf) = parse_file(http, site, &json!({ "path": &c[1] })) {
                // The same file as one already listed (same hash).
                if mf.sha256.as_ref().is_some_and(|s| !known.insert(s.clone())) {
                    continue;
                }
                if seen.insert(mf.url.clone()) {
                    files.push(mf);
                }
            }
        }
    }
    let text = match &html {
        Some(h) => strip_html(h),
        None => s(v, "substring")
            .map(|t| strip_html(&t))
            .unwrap_or_default(),
    };
    let tags = match v.get("tags") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|t| t.as_str().map(str::to_string))
            .collect(),
        // Pawchive: a Postgres array literal, `{animation,"two words"}`.
        Some(Value::String(t)) => pg_array(t),
        _ => Vec::new(),
    };
    let published = ts(v, "published");
    // A preview image (Pawchive "preview_only") still makes a good card cover.
    let cover_url = v
        .get("file")
        .filter(|f| {
            f.get("preview_only")
                .and_then(|p| p.as_bool())
                .unwrap_or(false)
        })
        .and_then(|f| s(f, "path"))
        .map(|p| thumb_for(http, site, &p));
    // Deferred attachments without a link (Pawchive lists) still mean the
    // post has media.
    let unlisted_files = v
        .get("attachments")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter(|f| {
                    f.get("deferred").and_then(|d| d.as_bool()).unwrap_or(false)
                        && s(f, "temp_url").is_none()
                        && s(f, "temp_download_url").is_none()
                })
                .count() as i64
        })
        .unwrap_or(0);
    Some(Post {
        unlisted_files,
        links: vec![],
        cover_url,
        site,
        service: s(v, "service").unwrap_or_default(),
        creator_id: s(v, "user").unwrap_or_default(),
        creator_name: None,
        title: s(v, "title").unwrap_or_default(),
        text,
        html: if is_detail { html } else { None },
        published: if published > 0 {
            published
        } else {
            ts(v, "added")
        },
        added: ts(v, "added"),
        edited: Some(ts(v, "edited")).filter(|&timestamp| timestamp > 0),
        files,
        tags,
        is_detail,
        prev_id: s(v, "prev"),
        next_id: s(v, "next"),
        id,
        passwords: Vec::new(),
        skipped: Vec::new(),
        versions: Vec::new(),
        auto_tags: None,
        embed: parse_embed(v),
        revisions: Vec::new(),
        // Pawchive: the post has only previews of its files so far.
        preview: (v.get("has_full").and_then(|h| h.as_bool()) == Some(false)).then(|| crate::sites::PreviewOnly {
            state: s(v, "preview_state"),
            same_as: None,
            since: 0,
        }),
    })
}

/// The post's attached link (`embed`), if it has a usable URL.
fn parse_embed(v: &Value) -> Option<crate::sites::PostEmbed> {
    let e = v.get("embed")?;
    let url = s(e, "url").filter(|u| u.starts_with("http://") || u.starts_with("https://"))?;
    let text = |k: &str| {
        s(e, k)
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
    };
    Some(crate::sites::PostEmbed {
        url,
        subject: text("subject"),
        description: text("description"),
        provider: text("provider"),
    })
}

/// Minimal HTML → text for previews and metadata (the UI renders real HTML).
pub fn strip_html(h: &str) -> String {
    let mut out = String::with_capacity(h.len());
    let mut in_tag = false;
    let mut tag = String::new();
    for c in h.chars() {
        match (in_tag, c) {
            (false, '<') => {
                in_tag = true;
                tag.clear();
            }
            (true, '>') => {
                in_tag = false;
                let closing = tag.starts_with('/');
                let t = tag
                    .trim_start_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let t = t.trim_end_matches('/');
                let block = matches!(
                    t,
                    "p" | "div" | "li" | "h1" | "h2" | "h3" | "h4" | "tr" | "blockquote"
                );
                if t == "br" || (closing && block) {
                    out.push('\n');
                }
            }
            (true, c) => tag.push(c),
            (false, c) => out.push(c),
        }
    }
    let out = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");
    let mut lines: Vec<&str> = out.lines().map(str::trim).collect();
    lines.dedup_by(|a, b| a.is_empty() && b.is_empty());
    lines.join("\n").trim().to_string()
}

pub async fn creator_index(http: &Http, site: SiteId) -> Result<Vec<Creator>> {
    // Not cached in http_cache: it is large and goes straight into the creators table.
    let v = http
        .get_json(site, &api(http, site, "/creators"), None)
        .await?;
    let arr = v
        .as_array()
        .ok_or_else(|| Error::other("unexpected creators response"))?;
    Ok(arr
        .iter()
        .filter_map(|c| parse_creator(http, site, c))
        .collect())
}

pub async fn profile(http: &Http, site: SiteId, service: &str, id: &str) -> Result<Creator> {
    let url = api(
        http,
        site,
        &format!("/{}/user/{}/profile", service, enc(id)),
    );
    let v = http
        .get_json(site, &url, Some(Duration::from_secs(600)))
        .await?;
    parse_creator(http, site, &v).ok_or(Error::NotFound)
}

/// The profile's `public_id`: for Patreon the creator's vanity name (what
/// cum.st calls them), for Coomer's OnlyFans pages (keyed by username) the
/// OnlyFans number (cum.st's ID).
pub async fn public_id(
    http: &Http,
    site: SiteId,
    service: &str,
    id: &str,
) -> Result<Option<String>> {
    let url = api(
        http,
        site,
        &format!("/{}/user/{}/profile", service, enc(id)),
    );
    let v = http
        .get_json(site, &url, Some(Duration::from_secs(600)))
        .await?;
    Ok(s(&v, "public_id"))
}

/// `{a,"b c",d}` -> ["a", "b c", "d"].
fn pg_array(t: &str) -> Vec<String> {
    let inner = t.trim().trim_start_matches('{').trim_end_matches('}');
    let (mut out, mut cur, mut quoted, mut escaped) = (Vec::new(), String::new(), false, false);
    for c in inner.chars() {
        match c {
            _ if escaped => {
                cur.push(c);
                escaped = false;
            }
            '\\' => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out.into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty() && t != "NULL")
        .collect()
}

fn tag_counts(v: &Value) -> Vec<TagCount> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|t| {
                    let tag = s(t, "tag")?;
                    (!junk_tag(&tag)).then(|| TagCount {
                        label: tag.clone(),
                        tag,
                        count: i(t, "post_count").unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A creator's tags with post counts.
pub async fn creator_tags(
    http: &Http,
    site: SiteId,
    service: &str,
    id: &str,
) -> Result<Vec<TagCount>> {
    let url = api(http, site, &format!("/{}/user/{}/tags", service, enc(id)));
    let v = http
        .get_json(site, &url, Some(Duration::from_secs(3600)))
        .await?;
    Ok(tag_counts(&v))
}

/// The site's most used tags (Kemono and Coomer; Pawchive has none).
pub async fn site_tags(http: &Http, site: SiteId) -> Result<Vec<TagCount>> {
    let v = http
        .get_json(
            site,
            &api(http, site, "/posts/tags"),
            Some(Duration::from_secs(6 * 3600)),
        )
        .await?;
    Ok(tag_counts(&v))
}

pub async fn creator_posts(
    http: &Http,
    site: SiteId,
    service: &str,
    id: &str,
    q: &PostQuery,
    ttl: Option<Duration>,
) -> Result<Page<Post>> {
    let mut url = api(
        http,
        site,
        &format!("/{}/user/{}/posts?o={}", service, enc(id), q.offset),
    );
    if let Some(term) = q.q.as_deref().filter(|t| !t.trim().is_empty()) {
        url.push_str(&format!("&q={}", enc(term.trim())));
    }
    if let Some(tag) = q.tag.as_deref().filter(|t| !t.trim().is_empty()) {
        url.push_str(&format!("&tag={}", enc(tag.trim())));
    }
    let v = match http.get_json(site, &url, ttl).await {
        Ok(v) => v,
        // Past the last page the API answers 400 "Offset N is bigger than total count".
        Err(Error::Api {
            status: 400,
            message,
            ..
        }) if message.contains("Offset") => Value::Array(vec![]),
        Err(e) => return Err(e),
    };
    let items: Vec<Post> = v
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| parse_post(http, site, p, false))
                .collect()
        })
        .unwrap_or_default();
    Ok(Page {
        has_more: items.len() as i64 >= PAGE_SIZE,
        offset: q.offset,
        next_offset: q.offset + items.len() as i64,
        total: None,
        items,
    })
}

/// The steps the site-wide post list's offset must keep to (Pawchive's
/// answers anything else with HTTP 400).
fn feed_step(site: SiteId) -> i64 {
    match site {
        SiteId::Pawchive => 150,
        _ => PAGE_SIZE,
    }
}

pub async fn posts(http: &Http, site: SiteId, q: &PostQuery) -> Result<Page<Post>> {
    // An offset between steps (the merged feed carries on where it stopped
    // listing): the page from the step before, less the posts before it.
    let step = feed_step(site);
    let skip = q.offset.max(0) % step;
    let mut url = api(http, site, &format!("/posts?o={}", q.offset.max(0) - skip));
    if let Some(term) = q.q.as_deref().filter(|t| !t.trim().is_empty()) {
        url.push_str(&format!("&q={}", enc(term.trim())));
    }
    if let Some(tag) = q.tag.as_deref().filter(|t| !t.trim().is_empty()) {
        url.push_str(&format!("&tag={}", enc(tag.trim())));
    }
    let v = http
        .get_json(site, &url, Some(Duration::from_secs(300)))
        .await?;
    // Kemono/Coomer wrap the feed as {count, posts}; Pawchive returns a plain array.
    let list = v
        .get("posts")
        .and_then(|a| a.as_array())
        .or_else(|| v.as_array());
    let raw = list.map_or(0, |a| a.len() as i64);
    let items: Vec<Post> = list
        .map(|a| {
            a.iter()
                .skip(skip as usize)
                .filter_map(|p| parse_post(http, site, p, false))
                .collect()
        })
        .unwrap_or_default();
    let total = i(&v, "count");
    let end = q.offset.max(0) - skip + raw;
    Ok(Page {
        has_more: raw >= PAGE_SIZE && total.is_none_or(|t| end < t),
        offset: q.offset,
        next_offset: end.max(q.offset + 1),
        total,
        items,
    })
}

pub async fn post(
    http: &Http,
    site: SiteId,
    service: &str,
    creator_id: &str,
    post_id: &str,
) -> Result<Post> {
    post_with_ttl(
        http,
        site,
        service,
        creator_id,
        post_id,
        Some(Duration::from_secs(3600)),
    )
    .await
}

/// `ttl: None` always asks the site (e.g. to get fresh signed file links).
pub async fn post_with_ttl(
    http: &Http,
    site: SiteId,
    service: &str,
    creator_id: &str,
    post_id: &str,
    ttl: Option<Duration>,
) -> Result<Post> {
    let url = api(
        http,
        site,
        &format!(
            "/{}/user/{}/post/{}",
            service,
            enc(creator_id),
            enc(post_id)
        ),
    );
    let v = match ttl {
        None => http.get_json_fresh(site, &url).await?,
        Some(_) => http.get_json(site, &url, ttl).await?,
    };
    let p = v.get("post").unwrap_or(&v);
    let mut post = parse_post(http, site, p, true).ok_or(Error::NotFound)?;
    post.revisions = parse_revisions(http, site, &v, &post);
    Ok(post)
}

/// Earlier versions the site kept (`props.revisions`: `[[n, post], ...]`;
/// the current version is the one without a `revision_id`), each reduced
/// to what it has that the current version doesn't.
fn parse_revisions(
    http: &Http,
    site: SiteId,
    v: &Value,
    current: &Post,
) -> Vec<crate::revisions::Revision> {
    let Some(list) = v.pointer("/props/revisions").and_then(|r| r.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in list {
        let r = item.get(1).unwrap_or(item);
        let Some(id) = r.get("revision_id").and_then(|i| {
            i.as_i64()
                .map(|n| n.to_string())
                .or_else(|| i.as_str().map(str::to_string))
        }) else {
            continue;
        };
        let Some(old) = parse_post(http, site, r, true) else {
            continue;
        };
        if let Some(d) = crate::revisions::diff(current, &old, id, ts(r, "edited"), ts(r, "added"))
        {
            out.push(d);
        }
    }
    let mut p = current.clone();
    p.revisions = out;
    crate::revisions::merge(&mut p, Vec::new());
    p.revisions
}

pub async fn login(http: &Http, site: SiteId, username: &str, password: &str) -> Result<String> {
    if site.form_login() {
        return form_login(http, site, username, password).await;
    }
    let url = api(http, site, "/authentication/login");
    let cookies = http
        .post_for_cookies(
            site,
            &url,
            &json!({ "username": username, "password": password }),
        )
        .await?;
    if !cookies.contains("session=") {
        return Err(Error::other(
            "login succeeded but no session cookie was returned",
        ));
    }
    Ok(cookies)
}

/// Pawchive: POST the website's login form. A wrong password redirects back
/// to the login page; a right one redirects on and sets the `session` cookie.
async fn form_login(http: &Http, site: SiteId, username: &str, password: &str) -> Result<String> {
    let client = http
        .builder()?
        .user_agent(concat!("StashDDL/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let req = client
        .post(format!("{}/account/login", http.base(site)))
        .form(&[
            ("username", username),
            ("password", password),
            ("location", "/artists"),
        ]);
    let r = http.send(req).await?;
    crate::logins::check_temporary_response(site.label(), r.status().as_u16())?;
    let location = r
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let cookies: Vec<String> = r
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next())
        .map(|kv| kv.trim().to_string())
        .filter(|kv| kv.starts_with("session="))
        .collect();
    if !r.status().is_redirection() || location.contains("/account/login") || cookies.is_empty() {
        return Err(Error::Api {
            site: site.label().into(),
            status: 401,
            message: "username or password is incorrect".into(),
        });
    }
    Ok(cookies.join("; "))
}

/// Favorite posts of the logged-in account.
pub async fn favorite_posts(http: &Http, site: SiteId) -> Result<Vec<Post>> {
    let v = http
        .get_json(site, &api(http, site, "/account/favorites?type=post"), None)
        .await?;
    Ok(v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| parse_post(http, site, p, false))
                .collect()
        })
        .unwrap_or_default())
}

pub async fn favorite_creators(http: &Http, site: SiteId) -> Result<Vec<Creator>> {
    let v = http
        .get_json(
            site,
            &api(http, site, "/account/favorites?type=artist"),
            None,
        )
        .await?;
    Ok(v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|c| parse_creator(http, site, c))
                .collect()
        })
        .unwrap_or_default())
}

pub async fn set_favorite(
    http: &Http,
    site: SiteId,
    service: &str,
    id: &str,
    fav: bool,
) -> Result<()> {
    let url = api(
        http,
        site,
        &format!("/favorites/creator/{}/{}", service, enc(id)),
    );
    let method = if fav { Method::POST } else { Method::DELETE };
    http.api(site, method, &url, None).await?;
    Ok(())
}

/// Find a post's creator from its source-platform id (Kemono/Coomer:
/// GET /api/v1/{service}/post/{id} -> {artist_id}). None when not archived.
pub async fn lookup_post(
    http: &Http,
    site: SiteId,
    service: &str,
    post_id: &str,
) -> Result<Option<String>> {
    let url = api(http, site, &format!("/{}/post/{}", service, enc(post_id)));
    match http
        .get_json(site, &url, Some(Duration::from_secs(86400)))
        .await
    {
        Ok(v) => Ok(s(&v, "artist_id")),
        Err(Error::NotFound) => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn archive_passwords_from_the_post_page() {
        let html = r#"<ul class="post__attachments" data-archive-locks="/x">
          <li class="post__attachment" data-archive="4463E92271F36113DD83FA2848F13A4889437E56835F4AFBD010AF46372AAE17" data-archive-testable="1" data-archive-password="breast&amp;er">
          <li class="post__attachment" data-archive="4f0dc9efd279fe45a977a1e83df89ef52eacbb93ba2ca5b26380c41cf63fa91a" data-archive-testable="1">
          <li data-archive-password="simply" data-archive="306b12d11ed4118fb5389342350223847dfd2d113fc318069a187608b03ddeb9">"#;
        let m = super::parse_archive_passwords(html);
        assert_eq!(m.len(), 2);
        assert_eq!(
            m["4463e92271f36113dd83fa2848f13a4889437e56835f4afbd010af46372aae17"],
            "breast&er"
        );
        assert_eq!(
            m["306b12d11ed4118fb5389342350223847dfd2d113fc318069a187608b03ddeb9"],
            "simply"
        );
    }

    #[test]
    fn images_in_the_post_text_are_files() {
        use crate::db::Db;
        use crate::http::Http;
        use crate::sites::SiteId;
        let path = std::env::temp_dir().join(format!("sddl-inl-{}.db", std::process::id()));
        let http = Http::new(Db::open(&path).unwrap()).unwrap();
        let a = "afe48f1c2c5c9542bf5fd817a9aae23efb0233d9bbb0070cf9cbf3cb55ccce1e";
        let b = "63495e5ed142309357bfb6619ed7965dedd1f07e8330556aceae2219f6553599";
        let v = serde_json::json!({
            "id": "147744452", "user": "77270334", "service": "patreon", "title": "Update",
            "edited": "2026-10-01T01:02:03",
            "content": format!(
                "<p>Hey</p><img src=\"/af/e4/{a}.gif\"><p><img alt=x src='https://kemono.cr/63/49/{b}.gif'></p>\
                 <img src=\"/30/6b/{a}.gif\"><img src=\"https://example.com/x.png\">"
            ),
            "file": {"name": "mercy_intro.png", "path": format!("/30/6b/{b}.png")},
            "attachments": [],
        });
        let p = super::parse_post(&http, SiteId::Kemono, &v, true).unwrap();
        let pawchive = super::parse_post(&http, SiteId::Pawchive, &v, true).unwrap();
        assert_eq!(pawchive.edited, Some(1790816523));
        let names: Vec<_> = p.files.iter().map(|f| f.name.as_str()).collect();
        // The file, then the first inline image; the second inline image is
        // the same file as the post's own (same hash), and other sites' images
        // aren't files of the post.
        assert_eq!(
            names,
            vec!["mercy_intro.png".to_string(), format!("{a}.gif")]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn pawchive_tags_are_a_postgres_array() {
        assert_eq!(
            super::pg_array("{animation,overwatch}"),
            vec!["animation", "overwatch"]
        );
        assert_eq!(
            super::pg_array(r#"{"two words","with \"quote\"",x}"#),
            vec!["two words", "with \"quote\"", "x"]
        );
        assert!(super::pg_array("{}").is_empty());
    }

    use super::*;

    #[test]
    fn strips_html() {
        assert_eq!(
            strip_html("<p>Hello &amp; <b>bye</b></p><p>x</p>"),
            "Hello & bye\nx"
        );
    }
}
