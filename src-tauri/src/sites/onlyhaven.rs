//! cum.st ("OnlyHaven") adapter. Public read-only API documented at
//! {base}/swagger/openapi.yaml.
//!
//!   GET /api/v1/creators?o&n&q&service&sort      {total, creators}
//!   GET /api/v1/{service}/user/{id}/profile
//!   GET /api/v1/{service}/user/{id}/posts?o&n&q&type&sort   {total, posts}
//!   GET /api/v1/{service}/user/{id}/post/{postId}
//!   GET /api/v1/posts?o&n&q&service&type&sort    {total, posts}
//! Media:  https://cdn.{host}/media/{sha256}/{variant}   (variant e.g. original.mp4)
//! Thumbs: https://img.{host}/thumbnail/{sha256}/preview.webp
//! Login:  POST /api/auth/sign-in/username (Better Auth) -> session cookie
//!
//! Search goes to the API. The local creator list (for the merged All sites
//! list) is built from the "recently updated" pages: once through the
//! creators with content, slowly (a couple of hours, at an uneven pace) and
//! resumably, then only the pages that are new since the last run.

use std::time::Duration;

use serde_json::{json, Value};

use super::{
    i, junk_tag, s, Creator, MediaFile, MediaKind, Page, Post, PostQuery, SiteId, TagCount,
};
use crate::error::{Error, Result};
use crate::http::Http;

pub const PAGE_SIZE: i64 = 50;

fn api(http: &Http, site: SiteId, path: &str) -> String {
    format!("{}/api/v1{}", http.base(site), path)
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

fn push_param(url: &mut String, k: &str, v: Option<&str>) {
    if let Some(v) = v.map(str::trim).filter(|v| !v.is_empty()) {
        url.push_str(&format!("&{k}={}", enc(v)));
    }
}

/// Creator images live at a fixed path on the image host (the site adds a
/// `?v=` cache-buster we don't need).
pub fn avatar_url(http: &Http, site: SiteId, service: &str, id: &str) -> String {
    format!(
        "https://img.{}/creator/{}/{}/avatar.webp",
        http.host(site),
        service,
        enc(id)
    )
}

pub fn banner_url(http: &Http, site: SiteId, service: &str, id: &str) -> String {
    format!(
        "https://img.{}/creator/{}/{}/header.webp",
        http.host(site),
        service,
        enc(id)
    )
}

fn parse_creator(http: &Http, site: SiteId, v: &Value) -> Option<Creator> {
    let service = s(v, "service")?;
    let id = s(v, "id")?;
    // Thumbhash present = the creator has that image.
    let avatar = v.get("avatarThumbhash").is_some_and(|h| h.is_string());
    let header = v.get("headerThumbhash").is_some_and(|h| h.is_string());
    Some(Creator {
        site,
        avatar_url: avatar.then(|| avatar_url(http, site, &service, &id)),
        banner_url: header.then(|| banner_url(http, site, &service, &id)),
        service,
        id,
        name: s(v, "name").unwrap_or_default(),
        display_name: s(v, "displayName"),
        avatar_thumbhash: s(v, "avatarThumbhash"),
        indexed: i(v, "indexed").unwrap_or(0),
        updated: i(v, "contentUpdated")
            .filter(|t| *t > 0)
            .or_else(|| i(v, "updated"))
            .unwrap_or(0),
        favorited: i(v, "bookmarked").unwrap_or(0),
        post_count: i(v, "postCount"),
    })
}

fn ext_from_mime(m: &str) -> &str {
    match m {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        _ => "bin",
    }
}

fn parse_file(http: &Http, site: SiteId, a: &Value) -> Option<MediaFile> {
    let sha = s(a, "sha256").or_else(|| s(a, "storageKey"))?;
    let mime = s(a, "mimeType").unwrap_or_default();
    let variants = a.get("variants").and_then(|v| v.as_array());
    let variant = variants
        .and_then(|vs| {
            vs.iter()
                .find(|v| s(v, "name").is_some_and(|n| n.starts_with("original")))
                .or_else(|| vs.first())
        })
        .and_then(|v| s(v, "name"))
        .unwrap_or_else(|| format!("original.{}", ext_from_mime(&mime)));
    let size = variants
        .and_then(|vs| {
            vs.iter()
                .find(|v| s(v, "name").as_deref() == Some(variant.as_str()))
        })
        .and_then(|v| i(v, "bytes"))
        .or_else(|| i(a, "bytes"));
    let ext = variant.rsplit('.').next().unwrap_or("bin").to_string();
    let name = s(a, "originalFilename").unwrap_or_else(|| format!("{sha}.{ext}"));
    let kind = match s(a, "kind").as_deref() {
        Some("image" | "gif") => MediaKind::Image,
        Some("video") => MediaKind::Video,
        Some("audio") => MediaKind::Audio,
        _ => MediaKind::from_name(&name),
    };
    let host = http.host(site);
    // Other versions of the same media (e.g. 720p.mp4, 240p.mp4), best first:
    // used only if the original can't be downloaded.
    let mut alternates: Vec<super::Alternate> = variants
        .map(|vs| {
            vs.iter()
                .filter_map(|v| {
                    let name = s(v, "name")?;
                    (name != variant).then(|| super::Alternate {
                        url: format!("https://cdn.{host}/media/{sha}/{name}"),
                        label: name
                            .rsplit_once('.')
                            .map(|(stem, _)| stem.to_string())
                            .unwrap_or(name.clone()),
                        size: i(v, "bytes"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    alternates.sort_by_key(|a| std::cmp::Reverse(a.size.unwrap_or(0)));
    Some(MediaFile {
        preview_only: a.get("previewOnly").and_then(Value::as_bool) == Some(true),
        alternates,
        url: format!("https://cdn.{host}/media/{sha}/{variant}"),
        thumb_url: matches!(kind, MediaKind::Image | MediaKind::Video)
            .then(|| format!("https://img.{host}/thumbnail/{sha}/preview.webp")),
        thumbhash: s(a, "previewThumbhash"),
        sha256: Some(sha),
        md5: None,
        uploaded: None,
        size,
        width: i(a, "width"),
        height: i(a, "height"),
        duration_ms: i(a, "durationMs"),
        name,
        kind,
    })
}

/// Parses posts and DMs. DM ids get the `dm-` prefix (see `super::DM_PREFIX`).
fn parse_post(
    http: &Http,
    site: SiteId,
    v: &Value,
    creator_id: Option<&str>,
    is_detail: bool,
    dm: bool,
) -> Option<Post> {
    let pre = if dm { super::DM_PREFIX } else { "" };
    let files: Vec<MediaFile> = v
        .get("attachments")
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(|f| parse_file(http, site, f)).collect())
        .unwrap_or_default();
    let preview = (!files.is_empty() && files.iter().all(|f| f.preview_only)).then_some(
        super::PreviewOnly { state: None, same_as: None, since: 0 },
    );
    let tags = v
        .get("tags")
        .and_then(|t| t.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|t| t.as_str().map(str::to_string).or_else(|| s(t, "label")))
                .collect()
        })
        .unwrap_or_default();
    let creator_name = s(v, "creatorName").or_else(|| v.get("creator").and_then(|c| s(c, "name")));
    Some(Post {
        site,
        service: s(v, "service")?,
        creator_id: s(v, "creatorId").or_else(|| creator_id.map(str::to_string))?,
        creator_name,
        id: format!("{pre}{}", s(v, "id")?),
        title: s(v, "title").unwrap_or_default(),
        text: s(v, "caption")
            .or_else(|| s(v, "captionText"))
            .or_else(|| s(v, "contentText"))
            .unwrap_or_default(),
        html: if is_detail { s(v, "captionHtml") } else { None },
        // No publish date on some posts: the date it was added stands in.
        published: i(v, "published").or_else(|| i(v, "added")).unwrap_or(0),
        added: i(v, "added").unwrap_or(0),
        edited: None,
        files,
        tags,
        is_detail,
        // This API's "prev" is the older post and "next" the newer one: the
        // other way round from Kemono's, which `prev_id`/`next_id` follow.
        prev_id: v
            .get("next")
            .and_then(|p| s(p, "id"))
            .map(|id| format!("{pre}{id}")),
        next_id: v
            .get("prev")
            .and_then(|p| s(p, "id"))
            .map(|id| format!("{pre}{id}")),
        cover_url: None,
        unlisted_files: 0,
        links: v
            .get("links")
            .and_then(|l| l.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|l| {
                        Some(super::PostLink {
                            url: s(l, "rawUrl")?,
                            resolved: l.get("resolved").and_then(|r| r.as_bool()).unwrap_or(false),
                            service: s(l, "service"),
                            creator_id: s(l, "creatorExternalId"),
                            post_id: s(l, "postExternalId"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        passwords: Vec::new(),
        skipped: Vec::new(),
        versions: Vec::new(),
        auto_tags: None,
        embed: None,
        revisions: Vec::new(),
        preview,
    })
}

fn post_page(
    http: &Http,
    site: SiteId,
    v: &Value,
    creator_id: Option<&str>,
    offset: i64,
    dm: bool,
) -> Page<Post> {
    let items: Vec<Post> = v
        .get(if dm { "dms" } else { "posts" })
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|p| parse_post(http, site, p, creator_id, false, dm))
                .collect()
        })
        .unwrap_or_default();
    let total = i(v, "total");
    let approximate = v
        .get("approximate")
        .and_then(|a| a.as_bool())
        .unwrap_or(false);
    Page {
        has_more: items.len() as i64 >= PAGE_SIZE || (approximate && !items.is_empty()),
        offset,
        next_offset: offset + items.len() as i64,
        total: if approximate { None } else { total },
        items,
    }
}

pub async fn search_creators(
    http: &Http,
    site: SiteId,
    q: &super::CreatorQuery,
) -> Result<Page<Creator>> {
    let n = if q.limit > 0 {
        q.limit.min(PAGE_SIZE)
    } else {
        PAGE_SIZE
    };
    let mut url = api(http, site, &format!("/creators?o={}&n={}", q.offset, n));
    push_param(&mut url, "q", q.q.as_deref());
    push_param(&mut url, "service", q.service.as_deref());
    let sort = match q.sort.as_deref() {
        Some("updated") => "updated",
        Some("name") => "name",
        Some("indexed") => "indexed",
        _ => "bookmarked",
    };
    push_param(&mut url, "sort", Some(sort));
    let v = http
        .get_json(site, &url, Some(Duration::from_secs(600)))
        .await?;
    let items: Vec<Creator> = v
        .get("creators")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|c| parse_creator(http, site, c))
                .collect()
        })
        .unwrap_or_default();
    let total = i(&v, "total");
    Ok(Page {
        has_more: total.map_or(items.len() as i64 >= n, |t| {
            q.offset + (items.len() as i64) < t
        }),
        offset: q.offset,
        next_offset: q.offset + items.len() as i64,
        total,
        items,
    })
}

/// One page of the creators with content, most recently updated first (by
/// `contentUpdated`), for the local creator list. Never cached: the list
/// moves all the time.
pub async fn updated_creators(
    http: &Http,
    site: SiteId,
    offset: i64,
) -> Result<(Vec<Creator>, Option<i64>)> {
    let url = api(
        http,
        site,
        &format!("/creators?o={offset}&n={PAGE_SIZE}&sort=updated&content=imported"),
    );
    let v = http.get_json(site, &url, None).await?;
    let items = v
        .get("creators")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|c| parse_creator(http, site, c))
                .collect()
        })
        .unwrap_or_default();
    Ok((items, i(&v, "total")))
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

fn tag_counts(v: &Value, count_key: &str) -> Vec<TagCount> {
    v.get("tags")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|t| {
                    let tag = s(t, "slug")?;
                    let label = s(t, "label").unwrap_or_else(|| tag.clone());
                    (!junk_tag(&label)).then(|| TagCount {
                        tag,
                        label,
                        count: i(t, count_key).unwrap_or(0),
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
    Ok(tag_counts(&v, "count"))
}

/// The site's most used tags.
pub async fn site_tags(http: &Http, site: SiteId) -> Result<Vec<TagCount>> {
    let url = api(http, site, "/tags?n=300");
    let v = http
        .get_json(site, &url, Some(Duration::from_secs(6 * 3600)))
        .await?;
    Ok(tag_counts(&v, "posts"))
}

pub async fn creator_posts(
    http: &Http,
    site: SiteId,
    service: &str,
    id: &str,
    q: &PostQuery,
    ttl: Option<Duration>,
) -> Result<Page<Post>> {
    let kind = if q.dms { "dms" } else { "posts" };
    let mut url = api(
        http,
        site,
        &format!(
            "/{}/user/{}/{kind}?o={}&n={}",
            service,
            enc(id),
            q.offset,
            PAGE_SIZE
        ),
    );
    push_param(&mut url, "q", q.q.as_deref());
    push_param(&mut url, "type", q.media_type.as_deref());
    push_param(&mut url, "sort", q.sort.as_deref());
    push_param(&mut url, "tag", q.tag.as_deref());
    let v = http.get_json(site, &url, ttl).await?;
    Ok(post_page(http, site, &v, Some(id), q.offset, q.dms))
}

pub async fn posts(http: &Http, site: SiteId, q: &PostQuery) -> Result<Page<Post>> {
    let kind = if q.dms { "dms" } else { "posts" };
    let mut url = api(
        http,
        site,
        &format!("/{kind}?o={}&n={}", q.offset, PAGE_SIZE),
    );
    push_param(&mut url, "q", q.q.as_deref());
    push_param(&mut url, "service", q.service.as_deref());
    push_param(&mut url, "type", q.media_type.as_deref());
    push_param(&mut url, "sort", q.sort.as_deref());
    push_param(&mut url, "tag", q.tag.as_deref());
    let v = http
        .get_json(site, &url, Some(Duration::from_secs(300)))
        .await?;
    Ok(post_page(http, site, &v, None, q.offset, q.dms))
}

/// Post or DM detail (DM ids carry the `dm-` prefix).
pub async fn post(
    http: &Http,
    site: SiteId,
    service: &str,
    creator_id: &str,
    post_id: &str,
) -> Result<Post> {
    post_with_ttl(http, site, service, creator_id, post_id, Some(Duration::from_secs(3600))).await
}

pub async fn post_with_ttl(
    http: &Http,
    site: SiteId,
    service: &str,
    creator_id: &str,
    post_id: &str,
    ttl: Option<Duration>,
) -> Result<Post> {
    let (kind, raw, dm) = match post_id.strip_prefix(super::DM_PREFIX) {
        Some(uuid) => ("dm", uuid, true),
        None => ("post", post_id, false),
    };
    let url = api(
        http,
        site,
        &format!("/{}/user/{}/{kind}/{}", service, enc(creator_id), enc(raw)),
    );
    let v = match ttl {
        None => http.get_json_fresh(site, &url).await?,
        Some(_) => http.get_json(site, &url, ttl).await?,
    };
    parse_post(http, site, &v, Some(creator_id), true, dm).ok_or(Error::NotFound)
}

pub async fn login(http: &Http, site: SiteId, username: &str, password: &str) -> Result<String> {
    let url = format!("{}/api/auth/sign-in/username", http.base(site));
    let cookies = http
        .post_for_cookies(
            site,
            &url,
            &json!({ "username": username, "password": password, "rememberMe": true }),
        )
        .await?;
    if cookies.is_empty() {
        return Err(Error::other(
            "login succeeded but no session cookie was returned",
        ));
    }
    Ok(cookies)
}

/// Bookmarks of the logged-in account. cum.st has no JSON API for these; its
/// account pages (/account/bookmarks/{creators,posts,messages}) are loaded
/// on the server and their data is read from SvelteKit's `__data.json`.
/// `kind`: "creators" | "posts" | "messages". Experimental: written against
/// the site's code, not tested with a real account.
async fn bookmark_pages(http: &Http, site: SiteId, kind: &str) -> Result<Vec<Value>> {
    // The creators page lists `creators`; the posts and messages pages share
    // the feed component, whose list is `items` (post objects, 50 a page).
    let key = if kind == "creators" {
        "creators"
    } else {
        "items"
    };
    let mut out: Vec<Value> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for page in 1..=200 {
        let url = format!(
            "{}/account/bookmarks/{kind}/__data.json?page={page}",
            http.base(site)
        );
        let r = http.api(site, reqwest::Method::GET, &url, None).await?;
        let body: Value = r.json().await?;
        if body.get("type").and_then(|t| t.as_str()) == Some("redirect") {
            return Err(Error::Unauthorized(site.label().into()));
        }
        let (items, total) = bookmark_items(&body, key);
        let mut new = 0;
        for it in items {
            let id = format!(
                "{}:{}",
                s(&it, "service").unwrap_or_default(),
                s(&it, "id").unwrap_or_default()
            );
            if seen.insert(id) {
                out.push(it);
                new += 1;
            }
        }
        if new == 0 || total.is_some_and(|t| out.len() as i64 >= t) {
            break;
        }
    }
    Ok(out)
}

/// The list under `key` in a bookmark page's `__data.json`, and its total.
/// The page's own node comes last; layout nodes come first.
fn bookmark_items(body: &Value, key: &str) -> (Vec<Value>, Option<i64>) {
    let nodes = crate::devalue::sveltekit_nodes(body);
    if let Some(n) = nodes
        .iter()
        .rev()
        .find(|n| n.get(key).is_some_and(|a| a.is_array()))
    {
        let items = n[key].as_array().cloned().unwrap_or_default();
        return (items, n.get("total").and_then(|t| t.as_i64()));
    }
    let items = nodes
        .iter()
        .rev()
        .find_map(|n| crate::devalue::find_array(n, key))
        .cloned()
        .unwrap_or_default();
    (items, None)
}

pub async fn bookmarked_creators(http: &Http, site: SiteId) -> Result<Vec<Creator>> {
    Ok(bookmark_pages(http, site, "creators")
        .await?
        .iter()
        .filter_map(|c| parse_creator(http, site, c))
        .collect())
}

/// Bookmarked posts and DMs (DM ids get the `dm-` prefix).
pub async fn bookmarked_posts(http: &Http, site: SiteId) -> Result<Vec<Post>> {
    let mut out: Vec<Post> = bookmark_pages(http, site, "posts")
        .await?
        .iter()
        .filter_map(|p| parse_post(http, site, p, None, false, false))
        .collect();
    if let Ok(dms) = bookmark_pages(http, site, "messages").await {
        out.extend(
            dms.iter()
                .filter_map(|p| parse_post(http, site, p, None, false, true)),
        );
    }
    Ok(out)
}

/// Whether the stored session is still logged in (layout data has a user).
pub async fn logged_in(http: &Http, site: SiteId, candidate: Option<&str>) -> Result<bool> {
    let r = http
        .api_with_cookie(
            site,
            reqwest::Method::GET,
            &format!("{}/__data.json", http.base(site)),
            None,
            candidate,
        )
        .await?;
    let body: Value = r.json().await?;
    Ok(crate::devalue::sveltekit_nodes(&body)
        .first()
        .is_some_and(|n| !n["user"].is_null()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn original_variant_name_does_not_override_preview_flag() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open(&tmp.path().join("test.db")).unwrap();
        let http = crate::http::Http::new(db).unwrap();
        let mut json = serde_json::json!({
            "id": "1", "service": "patreon", "creatorId": "2",
            "attachments": [{"sha256": "a".repeat(64), "previewOnly": true,
                "kind": "image", "originalFilename": "page.png",
                "variants": [{"name": "original.png", "bytes": 300}]}]
        });
        let only = super::parse_post(&http, SiteId::Cumst, &json, None, true, false).unwrap();
        assert!(only.preview.is_some());
        assert!(only.files[0].preview_only);
        let mut original = json["attachments"][0].clone();
        original["previewOnly"] = serde_json::json!(false);
        original["sha256"] = serde_json::json!("b".repeat(64));
        json["attachments"].as_array_mut().unwrap().push(original);
        let mixed = super::parse_post(&http, SiteId::Cumst, &json, None, true, false).unwrap();
        assert!(mixed.preview.is_none());
        assert!(mixed.files[0].preview_only);
        assert!(!mixed.files[1].preview_only);
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn bookmark_items_come_from_the_page_node() {
        // Layout node (user), then the bookmarks/posts page node in devalue form:
        // { items: [{ id, service, creatorId, attachments: [] }], total: 1, hiddenCount: 0 }
        let body = json!({"type": "data", "nodes": [
            {"type": "data", "data": [{"user": 1}, {"name": 2}, "me"]},
            {"type": "skip"},
            {"type": "data", "data": [
                {"items": 1, "total": 7, "hiddenCount": 8},
                [2],
                {"id": 3, "service": 4, "creatorId": 5, "attachments": 6},
                "abc", "onlyfans", "creator1", [], 1, 0
            ]}
        ]});
        let (items, total) = bookmark_items(&body, "items");
        assert_eq!(total, Some(1));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], "abc");
        assert_eq!(items[0]["creatorId"], "creator1");
        let (none, _) = bookmark_items(&body, "creators");
        assert!(none.is_empty());
    }
}
