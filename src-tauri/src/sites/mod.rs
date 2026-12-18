//! Site adapters. kemono.cr and coomer.st run the Kemono API; cum.st runs a
//! different backend ("OnlyHaven"). Both are mapped onto the shared model
//! below so the rest of the app doesn't care which one it is talking to.

pub mod kemono;
pub mod onlyhaven;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SiteId {
    Kemono,
    Coomer,
    Cumst,
    /// pawchive.pw: a Kemono-framework clone (patreon, fanbox, subscribestar).
    Pawchive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Kemono,
    OnlyHaven,
}

impl SiteId {
    pub const ALL: [SiteId; 4] = [
        SiteId::Kemono,
        SiteId::Coomer,
        SiteId::Cumst,
        SiteId::Pawchive,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SiteId::Kemono => "kemono",
            SiteId::Coomer => "coomer",
            SiteId::Cumst => "cumst",
            SiteId::Pawchive => "pawchive",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "kemono" => Ok(SiteId::Kemono),
            "coomer" => Ok(SiteId::Coomer),
            "cumst" => Ok(SiteId::Cumst),
            "pawchive" => Ok(SiteId::Pawchive),
            _ => Err(Error::other(format!("unknown site '{s}'"))),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SiteId::Kemono => "Kemono",
            SiteId::Coomer => "Coomer",
            SiteId::Cumst => "Cum.st",
            SiteId::Pawchive => "Pawchive",
        }
    }

    pub fn default_base(self) -> &'static str {
        match self {
            SiteId::Kemono => "https://kemono.cr",
            SiteId::Coomer => "https://coomer.st",
            SiteId::Cumst => "https://cum.st",
            SiteId::Pawchive => "https://pawchive.pw",
        }
    }

    pub fn family(self) -> Family {
        match self {
            SiteId::Kemono | SiteId::Coomer | SiteId::Pawchive => Family::Kemono,
            SiteId::Cumst => Family::OnlyHaven,
        }
    }

    /// Whether the site publishes its full creator list (cached locally for search).
    pub fn has_creator_index(self) -> bool {
        self.family() == Family::Kemono
    }

    /// Whether a local list of the site's creators is kept: the full index
    /// on Kemono-type sites, a list loaded page by page on cum.st (search
    /// there still asks the site).
    pub fn keeps_creator_list(self) -> bool {
        true
    }

    pub fn services(self) -> &'static [&'static str] {
        match self {
            SiteId::Kemono => &[
                "patreon",
                "fanbox",
                "fantia",
                "afdian",
                "boosty",
                "dlsite",
                "gumroad",
                "subscribestar",
                "discord",
            ],
            SiteId::Coomer => &["onlyfans", "fansly", "candfans"],
            SiteId::Cumst => &["onlyfans", "fansly", "patreon"],
            SiteId::Pawchive => &["patreon", "fanbox", "subscribestar"],
        }
    }

    /// Kemono/Coomer spread identical files over n1-n4 file servers, so a
    /// download can fall back to another server. Pawchive's servers differ.
    pub fn file_mirrors(self) -> bool {
        matches!(self, SiteId::Kemono | SiteId::Coomer)
    }

    /// The post list doesn't carry usable file URLs (no server, deferred
    /// files): fetch each post's detail before queueing its files.
    pub fn files_need_detail(self) -> bool {
        matches!(self, SiteId::Pawchive)
    }

    /// Post lists miss some files: images placed in the post text (Kemono,
    /// Coomer keep them only in the detail's HTML; Pawchive lists them as
    /// attachments) or links only the detail has. Downloads read the detail.
    pub fn downloads_need_detail(self) -> bool {
        matches!(self, SiteId::Pawchive | SiteId::Kemono | SiteId::Coomer)
    }

    /// Avatars/banners live on img.<host> (Kemono, Coomer) or on the main
    /// host (Pawchive).
    pub fn icons_on_img_host(self) -> bool {
        !matches!(self, SiteId::Pawchive)
    }

    /// The site publishes creators' DMs with downloadable files (cum.st).
    pub fn has_dms(self) -> bool {
        matches!(self, SiteId::Cumst)
    }

    /// Has GET /api/v1/{service}/post/{id} -> {artist_id} (find a post's creator).
    pub fn has_post_lookup(self) -> bool {
        matches!(self, SiteId::Kemono | SiteId::Coomer)
    }

    /// The site-wide post search honours the search text (Pawchive's doesn't).
    pub fn has_post_search(self) -> bool {
        !matches!(self, SiteId::Pawchive)
    }

    /// The site-wide post feed filters by tag and has a tag list (Pawchive's
    /// doesn't; its creator pages do).
    pub fn has_tag_feed(self) -> bool {
        !matches!(self, SiteId::Pawchive)
    }

    /// Has a login we know how to use.
    pub fn supports_login(self) -> bool {
        true
    }

    /// Logs in through the website's form (Pawchive) instead of a JSON API.
    pub fn form_login(self) -> bool {
        matches!(self, SiteId::Pawchive)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteInfo {
    pub id: SiteId,
    pub label: String,
    pub base_url: String,
    pub services: Vec<String>,
    pub has_creator_index: bool,
    pub supports_favorites: bool,
    pub supports_login: bool,
    pub has_dms: bool,
    pub enabled: bool,
    pub hidden_services: Vec<String>,
    /// The site's post search covers all posts (Pawchive's ignores the query).
    pub has_post_search: bool,
    pub has_tag_feed: bool,
    pub default_limits: crate::settings::SiteLimits,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Creator {
    pub site: SiteId,
    pub service: String,
    pub id: String,
    pub name: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub banner_url: Option<String>,
    pub avatar_thumbhash: Option<String>,
    pub indexed: i64,
    pub updated: i64,
    pub favorited: i64,
    pub post_count: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Image,
    Video,
    Audio,
    Archive,
    Other,
}

impl MediaKind {
    pub fn from_name(name: &str) -> Self {
        let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        match ext.as_str() {
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif" | "bmp" | "jfif" | "heic" => {
                MediaKind::Image
            }
            "mp4" | "m4v" | "webm" | "mov" | "mkv" | "avi" | "wmv" | "flv" | "ts" => {
                MediaKind::Video
            }
            "mp3" | "m4a" | "wav" | "flac" | "ogg" | "opus" | "aac" => MediaKind::Audio,
            "zip" | "rar" | "7z" | "tar" | "gz" | "psd" | "clip" | "pdf" => MediaKind::Archive,
            _ => MediaKind::Other,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaFile {
    pub url: String,
    /// The source explicitly identified these bytes as a preview.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preview_only: bool,
    /// Lower-quality versions to fall back to if the original can't be
    /// downloaded, best first (cum.st video variants).
    #[serde(default)]
    pub alternates: Vec<Alternate>,
    pub name: String,
    pub kind: MediaKind,
    pub thumb_url: Option<String>,
    pub thumbhash: Option<String>,
    pub sha256: Option<String>,
    /// The file's MD5, when the host gives one (Gofile) or once downloaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub md5: Option<String>,
    /// When a file host says the file was uploaded (unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploaded: Option<i64>,
    pub size: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Alternate {
    pub url: String,
    /// e.g. "720p"
    pub label: String,
    pub size: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Post {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub creator_name: Option<String>,
    pub id: String,
    pub title: String,
    /// Plain-text preview (lists) or full body (detail).
    pub text: String,
    /// Untrusted HTML from the site; the UI sanitizes before rendering.
    pub html: Option<String>,
    pub published: i64,
    pub added: i64,
    /// The source's current post version timestamp, when supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited: Option<i64>,
    pub files: Vec<MediaFile>,
    pub tags: Vec<String>,
    /// True when fetched from the post-detail endpoint (full text).
    pub is_detail: bool,
    /// The creator's next newer post (Kemono's "prev").
    pub prev_id: Option<String>,
    /// The creator's next older post.
    pub next_id: Option<String>,
    /// Card image when the files themselves have no thumbnail (e.g. a
    /// preview-only image on Pawchive).
    #[serde(default)]
    pub cover_url: Option<String>,
    /// Files the post has that this listing couldn't represent (Pawchive
    /// lists on-request files without a link). Used so such posts aren't
    /// mistaken for text-only.
    #[serde(default)]
    pub unlisted_files: i64,
    /// Links the site already resolved to other posts (cum.st post detail).
    #[serde(default)]
    pub links: Vec<PostLink>,
    /// Archive passwords found in the post text.
    #[serde(default)]
    pub passwords: Vec<String>,
    /// Files that won't be downloaded (lower resolutions of the same video,
    /// preview GIFs), with why. Set on the post page's copy.
    #[serde(default)]
    pub skipped: Vec<crate::variants::SkippedFile>,
    /// Versions of the same file the creator's file rules paired (twin
    /// and pair lines). Set on the post page's copy.
    #[serde(default)]
    pub versions: Vec<crate::filters::TwinPair>,
    /// The tags the tag rules give the post and its files. Set on the post
    /// page's copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_tags: Option<crate::autotags::AutoTags>,
    /// A link the creator attached to the post (Patreon's link posts:
    /// an article, a video page, a file host), shown as a preview card.
    #[serde(default)]
    pub embed: Option<PostEmbed>,
    /// Earlier versions of the post, with what they had that this one
    /// doesn't (files, links, passwords, text).
    #[serde(default)]
    pub revisions: Vec<crate::revisions::Revision>,
    /// The site has only previews (low-resolution copies) of the files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<PreviewOnly>,
}

/// A post whose files are only previews (low-resolution copies).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PreviewOnly {
    /// What the site says about getting the full files (Pawchive's
    /// `preview_state`, e.g. "pending").
    pub state: Option<String>,
    /// Set when this copy was found to have the same files as the post on
    /// that site, which said its files are only previews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_as: Option<SiteId>,
    /// When it was first noticed (unix seconds).
    #[serde(default)]
    pub since: i64,
}

impl Post {
    /// A source-level preview marker applies to hosted attachments, not
    /// separately linked files (e.g. a MEGA archive with the originals).
    pub(crate) fn is_preview_attachment(&self, file: &MediaFile) -> bool {
        file.preview_only || (self.preview.is_some()
            && crate::external::detect(&file.url).is_none())
    }

    /// The best date StashDDL has for the post, used for sorting: the
    /// source service's publish date; failing that (some mirrors have only
    /// their own date, some old posts none), the earliest date a mirror or
    /// one of its versions was seen.
    pub fn best_date(&self) -> i64 {
        if self.published > 0 {
            return self.published;
        }
        std::iter::once(self.added)
            .chain(self.revisions.iter().flat_map(|r| [r.edited, r.added]))
            .filter(|&t| t > 0)
            .min()
            .unwrap_or(0)
    }
}

/// A post's attached link and the site's preview of it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostEmbed {
    pub url: String,
    pub subject: Option<String>,
    pub description: Option<String>,
    pub provider: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostLink {
    pub url: String,
    pub resolved: bool,
    pub service: Option<String>,
    pub creator_id: Option<String>,
    pub post_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    pub items: Vec<T>,
    pub offset: i64,
    /// Where the next page starts. Counted from what the site returned, so it
    /// stays right when items are filtered out locally (blacklist).
    pub next_offset: i64,
    pub total: Option<i64>,
    pub has_more: bool,
}

/// Query for any post feed (global or per creator).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PostQuery {
    pub offset: i64,
    pub q: Option<String>,
    pub service: Option<String>,
    /// OnlyHaven only: photos|videos|audio|text|media
    pub media_type: Option<String>,
    /// OnlyHaven only: recent|oldest|popular|...
    pub sort: Option<String>,
    /// List DMs instead of posts (sites with `has_dms`).
    pub dms: bool,
    /// Only posts with this tag (a creator's tag, or a site-wide one).
    pub tag: Option<String>,
}

/// A tag and how many posts have it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagCount {
    /// What to filter by (cum.st: the slug).
    pub tag: String,
    /// How the site writes it.
    pub label: String,
    pub count: i64,
}

/// Tags that are scraping leftovers ("advertising</p>", "#") rather than tags.
pub(crate) fn junk_tag(t: &str) -> bool {
    let t = t.trim();
    t.is_empty() || t.contains('<') || t.contains('>') || t.chars().all(|c| c == '#')
}

/// DMs are stored alongside posts with this prefix on their id.
pub const DM_PREFIX: &str = "dm-";

pub fn is_dm_id(id: &str) -> bool {
    id.starts_with(DM_PREFIX)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreatorQuery {
    pub offset: i64,
    pub limit: i64,
    pub q: Option<String>,
    pub service: Option<String>,
    /// favorited|updated|name|indexed
    pub sort: Option<String>,
}

// ---- small JSON helpers shared by adapters ----------------------------------

pub(crate) fn s(v: &serde_json::Value, k: &str) -> Option<String> {
    match v.get(k)? {
        serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(crate) fn i(v: &serde_json::Value, k: &str) -> Option<i64> {
    match v.get(k)? {
        serde_json::Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        serde_json::Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// Timestamps come back as unix seconds or as naive ISO strings (UTC) depending
/// on the endpoint.
pub(crate) fn ts(v: &serde_json::Value, k: &str) -> i64 {
    match v.get(k) {
        Some(serde_json::Value::Number(n)) => n.as_f64().unwrap_or(0.0) as i64,
        Some(serde_json::Value::String(s)) => parse_iso(s).unwrap_or(0),
        _ => 0,
    }
}

pub(crate) fn parse_iso(s: &str) -> Option<i64> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp());
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s, fmt) {
            return Some(dt.and_utc().timestamp());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_timestamps() {
        assert_eq!(parse_iso("2026-01-07T17:20:52"), Some(1767806452));
        assert_eq!(parse_iso("2026-04-04T23:09:57.010211"), Some(1775344197));
        assert_eq!(parse_iso("garbage"), None);
    }

    #[test]
    fn media_kinds() {
        assert_eq!(MediaKind::from_name("a.MP4"), MediaKind::Video);
        assert_eq!(MediaKind::from_name("a.jpeg"), MediaKind::Image);
        assert_eq!(MediaKind::from_name("noext"), MediaKind::Other);
    }
}
