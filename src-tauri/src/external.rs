//! Files that creators host elsewhere and link from a post: MEGA, Google
//! Drive, catbox, pixeldrain, Dropbox, RedGifs, Gofile, and (in
//! `filehosts.rs`) MediaFire, Bunkr, KrakenFiles, Workupload, files.fm and
//! OneDrive. Links are found in the post body,
//! listed (folder links give several files) with their names and sizes, and
//! become ordinary files of the post. At download time each link is turned
//! into a fresh direct URL (`source`); MEGA files arrive encrypted and are
//! decrypted while streaming (AES-128-CTR, so resuming at any byte works).

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::LazyLock;

use aes::cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};
use regex::Regex;
use reqwest::header::{CONTENT_DISPOSITION, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::http::Http;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Host {
    Mega,
    GoogleDrive,
    Catbox,
    Pixeldrain,
    Dropbox,
    Redgifs,
    Gofile,
    Filen,
    Mediafire,
    Bunkr,
    Krakenfiles,
    Workupload,
    FilesFm,
    OneDrive,
    /// Catbox Spaces (`<name>.catbox.cloud`): an artist's own pages of
    /// packs, often with a password from the post.
    CatboxCloud,
    Webmshare,
    /// Pixhost galleries and images.
    Pixhost,
    /// Pornhub video pages (other Pornhub links stay unsupported).
    Pornhub,
    /// Patreon's own file links (`*.patreonusercontent.com`), signed and
    /// working only until their `token-time`.
    Patreon,
}

impl Host {
    pub const ALL: [Host; 19] = [
        Host::Mega,
        Host::GoogleDrive,
        Host::Pixeldrain,
        Host::Dropbox,
        Host::Catbox,
        Host::Redgifs,
        Host::Gofile,
        Host::Filen,
        Host::Mediafire,
        Host::Bunkr,
        Host::Krakenfiles,
        Host::Workupload,
        Host::FilesFm,
        Host::OneDrive,
        Host::CatboxCloud,
        Host::Webmshare,
        Host::Pixhost,
        Host::Pornhub,
        Host::Patreon,
    ];

    /// Stable id (as serialized), used for download sources in the settings.
    pub fn key(self) -> &'static str {
        match self {
            Host::Mega => "mega",
            Host::GoogleDrive => "googledrive",
            Host::Catbox => "catbox",
            Host::Pixeldrain => "pixeldrain",
            Host::Dropbox => "dropbox",
            Host::Redgifs => "redgifs",
            Host::Gofile => "gofile",
            Host::Filen => "filen",
            Host::Mediafire => "mediafire",
            Host::Bunkr => "bunkr",
            Host::Krakenfiles => "krakenfiles",
            Host::Workupload => "workupload",
            Host::FilesFm => "filesfm",
            Host::OneDrive => "onedrive",
            Host::CatboxCloud => "catboxcloud",
            Host::Webmshare => "webmshare",
            Host::Pixhost => "pixhost",
            Host::Pornhub => "pornhub",
            Host::Patreon => "patreon",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Host::Mega => "MEGA",
            Host::GoogleDrive => "Google Drive",
            Host::Catbox => "catbox",
            Host::Pixeldrain => "pixeldrain",
            Host::Dropbox => "Dropbox",
            Host::Redgifs => "RedGifs",
            Host::Gofile => "Gofile",
            Host::Filen => "Filen",
            Host::Mediafire => "MediaFire",
            Host::Bunkr => "Bunkr",
            Host::Krakenfiles => "KrakenFiles",
            Host::Workupload => "Workupload",
            Host::FilesFm => "files.fm",
            Host::OneDrive => "OneDrive",
            Host::CatboxCloud => "Catbox Cloud",
            Host::Webmshare => "webmshare",
            Host::Pixhost => "Pixhost",
            Host::Pornhub => "Pornhub",
            Host::Patreon => "Patreon",
        }
    }

    /// Hosts that drop the uploader's file name for a generated one (catbox:
    /// `a1b2c3.mp4`, RedGifs: `WideOverdueMammoth.mp4`). When the same file
    /// is also on a host that keeps names, that name is used instead.
    pub fn generated_names(self) -> bool {
        matches!(self, Host::Catbox | Host::Redgifs)
    }

    /// When the same file is on several hosts, the lowest rank is kept:
    /// plain direct downloads first, MEGA (bandwidth quota) last.
    fn rank(self) -> u8 {
        match self {
            Host::Catbox => 0,
            Host::Patreon => 1,
            Host::Pixhost => 2,
            Host::Webmshare => 2,
            Host::Pornhub => 9,
            Host::Redgifs => 1,
            Host::Pixeldrain => 2,
            Host::Dropbox => 3,
            Host::Gofile => 4,
            Host::Filen => 13,
            Host::OneDrive => 5,
            Host::CatboxCloud => 6,
            Host::Mediafire => 6,
            Host::FilesFm => 7,
            Host::Krakenfiles => 8,
            Host::Bunkr => 9,
            Host::Workupload => 10,
            Host::GoogleDrive => 11,
            Host::Mega => 12,
        }
    }
}

/// One downloadable file behind an external link.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtFile {
    /// Link that identifies this one file (a folder link plus the file).
    pub url: String,
    pub name: String,
    pub size: Option<i64>,
    pub host: Host,
    /// The file's SHA-256 when the host gives one (pixeldrain, MediaFire,
    /// OneDrive): files already on disk are skipped before downloading, and
    /// the download is checked against it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// The file's MD5, when the host gives one (Gofile).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub md5: Option<String>,
    /// When the file was uploaded to the host, if it says (unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploaded: Option<i64>,
}

/// A host's date: unix seconds or milliseconds, as a number or a string, or
/// an ISO 8601 / `YYYY-MM-DD HH:MM:SS` (UTC) time.
pub fn date_value(v: &Value) -> Option<i64> {
    let t = match v {
        Value::Number(n) => n.as_i64()?,
        Value::String(s) => {
            let s = s.trim();
            if let Ok(n) = s.parse::<i64>() {
                n
            } else if let Ok(d) = chrono::DateTime::parse_from_rfc3339(s) {
                d.timestamp()
            } else {
                chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")
                    .ok()?
                    .and_utc()
                    .timestamp()
            }
        }
        _ => return None,
    };
    let t = if t > 100_000_000_000 { t / 1000 } else { t };
    (t > 0).then_some(t)
}

static HREF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)href\s*=\s*["']([^"']+)["']"#).unwrap());
static BARE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"https?://[^\s<>"']+"#).unwrap());

/// The host of a supported external link.
pub fn detect(url: &str) -> Option<Host> {
    let host = url
        .split("://")
        .nth(1)?
        .split(['/', '?', '#'])
        .next()?
        .to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    match host {
        "mega.nz" | "mega.co.nz" | "mega.io" => Some(Host::Mega),
        "drive.google.com" | "docs.google.com" | "drive.usercontent.google.com" => {
            Some(Host::GoogleDrive)
        }
        "files.catbox.moe" | "litter.catbox.moe" => Some(Host::Catbox),
        "pixeldrain.com" | "pixeldrain.net" => Some(Host::Pixeldrain),
        "dropbox.com" | "dl.dropboxusercontent.com" => Some(Host::Dropbox),
        "redgifs.com" | "v3.redgifs.com" | "i.redgifs.com" | "media.redgifs.com" => {
            Some(Host::Redgifs)
        }
        "gofile.io" => Some(Host::Gofile),
        "filen.io" | "app.filen.io" | "drive.filen.io" => Some(Host::Filen),
        "mediafire.com" => Some(Host::Mediafire),
        "krakenfiles.com" => Some(Host::Krakenfiles),
        "workupload.com" | "en.workupload.com" => Some(Host::Workupload),
        "files.fm" => Some(Host::FilesFm),
        "1drv.ms" | "onedrive.live.com" => Some(Host::OneDrive),
        h if h.ends_with(".catbox.cloud") => Some(Host::CatboxCloud),
        "webmshare.com" | "s1.webmshare.com" => Some(Host::Webmshare),
        h if h == "pixhost.to" || h.ends_with(".pixhost.to") => Some(Host::Pixhost),
        h if h.ends_with("patreonusercontent.com") => Some(Host::Patreon),
        // Video pages only; other Pornhub links stay unsupported.
        h if (h == "pornhub.com" || h.ends_with(".pornhub.com"))
            && (url.contains("viewkey=") || url.contains("/embed/")) =>
        {
            Some(Host::Pornhub)
        }
        // bunkr.cr, bunkr.si, bunkrr.su, ...: the domain keeps changing.
        h if matches!(h.split_once('.'), Some(("bunkr" | "bunkrr", tld)) if !tld.contains('.')) => {
            Some(Host::Bunkr)
        }
        _ => None,
    }
}

/// A stable form of a link, or None when it isn't a downloadable link of a
/// supported host (e.g. a Google Docs page or a catbox album).
pub fn canonical(url: &str) -> Option<String> {
    let url = html_unescape(url.trim().trim_end_matches(['.', ',', ')', ']']));
    match detect(&url)? {
        Host::Mega => {
            let after = url.split_once("://")?.1.split_once('/')?.1;
            if after.starts_with("#P!") {
                let (payload, child) = mega_protected_parts(after)?;
                return Some(match child {
                    Some(child) => format!("{MEGA_PROTECTED}{payload}/file/{child}"),
                    None => format!("{MEGA_PROTECTED}{payload}"),
                });
            }
            // Legacy forms: #!handle!key and #F!handle!key
            if let Some(rest) = after
                .strip_prefix("#F!")
                .or_else(|| after.strip_prefix("#!F!"))
            {
                let (h, k) = rest.split_once('!')?;
                return Some(format!("https://mega.nz/folder/{h}#{k}"));
            }
            if let Some(rest) = after.strip_prefix("#!") {
                let (h, k) = rest.split_once('!')?;
                return Some(format!("https://mega.nz/file/{h}#{k}"));
            }
            let (kind, rest) = after.split_once('/')?;
            if !matches!(kind, "file" | "folder") || !rest.contains('#') {
                return None;
            }
            if kind == "file" {
                let (id, key) = rest.split_once('#')?;
                // Some mirrors flatten link text and the next word together.
                // This is the fixed format of an ordinary MEGA file URL, not
                // a folder, child selector, or password-protected share.
                let url_char = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
                if id.len() == 8 && id.bytes().all(url_char) {
                    if let Some((valid, suffix)) = key.split_at_checked(43) {
                        if !suffix.is_empty() && valid.bytes().all(url_char)
                            && suffix.bytes().all(|b| b.is_ascii_alphabetic()) {
                            return Some(format!("https://mega.nz/file/{id}#{valid}"));
                        }
                    }
                }
            }
            Some(format!("https://mega.nz/{after}"))
        }
        Host::GoogleDrive => {
            let (folder, id, key) = gdrive_parts(&url)?;
            let path = if folder { "drive/folders" } else { "file/d" };
            Some(gdrive_with_key(&format!("https://drive.google.com/{path}/{id}"), key.as_deref()))
        }
        Host::Catbox => {
            let name = url.split('/').nth(3)?.split(['?', '#']).next()?;
            (name.contains('.')).then(|| url.split(['?', '#']).next().unwrap_or(&url).to_string())
        }
        Host::Pixeldrain => {
            static PD: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"pixeldrain\.(?:com|net)/(u|l|api/file|api/list)/(\w+)").unwrap()
            });
            let c = PD.captures(&url)?;
            let kind = if c[1].ends_with('l') || c[1].ends_with("list") {
                "l"
            } else {
                "u"
            };
            Some(format!("https://pixeldrain.com/{kind}/{}", &c[2]))
        }
        Host::Dropbox => {
            let base = url.split('#').next().unwrap_or(&url);
            let path = base.split("://").nth(1)?.split_once('/')?.1;
            if !(path.starts_with("s/") || path.starts_with("scl/") || path.starts_with("sh/")) {
                return None;
            }
            Some(base.to_string())
        }
        Host::Redgifs => Some(format!("{REDGIFS_WATCH}{}", redgifs_id(&url)?)),
        Host::Filen => crate::filen::canonical(&url),
        Host::Gofile => {
            let (id, file) = gofile_parts(&url)?;
            Some(match file {
                Some(f) => format!("{GOFILE_PAGE}{id}#{f}"),
                None => format!("{GOFILE_PAGE}{id}"),
            })
        }
        h => crate::filehosts::canonical(h, &url),
    }
}

/// Supported external links in a post body (HTML hrefs and bare URLs).
pub fn find_links(html: &str, text: &str) -> Vec<String> {
    static IMG_SRC: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?is)<img\b[^>]*?\bsrc\s*=\s*["']([^"']+)["']"#).unwrap());
    // Patreon pictures shown in the text: the sites keep them as the post's
    // own files (Patreon's copy is a smaller version behind an expiring link).
    let shown: Vec<String> = IMG_SRC
        .captures_iter(html)
        .filter_map(|c| canonical(&c[1]))
        .filter(|u| detect(u) == Some(Host::Patreon))
        .collect();
    let mut out: Vec<String> = Vec::new();
    let found = HREF
        .captures_iter(html)
        .map(|c| c[1].to_string())
        .chain(BARE.find_iter(html).map(|m| m.as_str().to_string()))
        .chain(BARE.find_iter(text).map(|m| m.as_str().to_string()));
    let mut keyless: Vec<(&'static str, String)> = Vec::new();
    for u in found {
        if let Some(c) = canonical(&u) {
            if !out.contains(&c) && !shown.contains(&c) {
                out.push(c);
            }
        } else if let Some(k) = mega_keyless(&u) {
            if !keyless.contains(&k) {
                keyless.push(k);
            }
        }
    }
    if !keyless.is_empty() {
        // A handle also linked with its key needs nothing more.
        keyless.retain(|(kind, h)| {
            !out.iter()
                .any(|l| l.starts_with(&format!("https://mega.nz/{kind}/{h}#")))
        });
        for link in mega_pair_keys(
            &keyless,
            &format!("{}\n{text}", crate::passwords::html_to_text(html)),
        ) {
            if !out.contains(&link) {
                out.push(link);
            }
        }
    }
    out
}

/// A MEGA link without its key: ("file" | "folder", handle). Posts often
/// give the key apart from the link ("Key: ...").
fn mega_keyless(url: &str) -> Option<(&'static str, String)> {
    static KEYLESS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^https?://(?:www\.)?mega\.(?:nz|co\.nz|io)/(?:(file|folder)/([A-Za-z0-9_-]{8})#?|#(F?)!([A-Za-z0-9_-]{8})!?)$").unwrap()
    });
    let url = html_unescape(url.trim().trim_end_matches(['.', ',', ')', ']']));
    let c = KEYLESS.captures(&url)?;
    Some(match (c.get(1), c.get(2), c.get(3), c.get(4)) {
        (Some(k), Some(h), _, _) => (
            if k.as_str().eq_ignore_ascii_case("folder") {
                "folder"
            } else {
                "file"
            },
            h.as_str().to_string(),
        ),
        (_, _, Some(f), Some(h)) => (
            if f.as_str().is_empty() {
                "file"
            } else {
                "folder"
            },
            h.as_str().to_string(),
        ),
        _ => return None,
    })
}

/// MEGA links put back together from keyless links and the keys written
/// elsewhere in the post: folder keys are 22 characters, file keys 43.
/// Keys go to links in the order both appear, and only when there are as
/// many keys of a length as links needing them (anything else would be a
/// guess).
fn mega_pair_keys(keyless: &[(&'static str, String)], body: &str) -> Vec<String> {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9_-]+").unwrap());
    // Keys aren't parts of links.
    let body = BARE.replace_all(body, " ");
    let mut keys: Vec<&str> = Vec::new();
    for t in TOKEN.find_iter(&body).map(|m| m.as_str()) {
        let looks_random =
            t.bytes().any(|b| b.is_ascii_uppercase()) && t.bytes().any(|b| b.is_ascii_lowercase());
        if (t.len() == 22 || t.len() == 43) && looks_random && !keys.contains(&t) {
            keys.push(t);
        }
    }
    let mut out = Vec::new();
    for (kind, len) in [("folder", 22), ("file", 43)] {
        let links: Vec<&String> = keyless
            .iter()
            .filter(|(k, _)| *k == kind)
            .map(|(_, h)| h)
            .collect();
        let ks: Vec<&str> = keys.iter().copied().filter(|k| k.len() == len).collect();
        if links.is_empty() || links.len() != ks.len() {
            continue;
        }
        for (h, k) in links.into_iter().zip(ks) {
            out.push(format!("https://mega.nz/{kind}/{h}#{k}"));
        }
    }
    out
}

/// Supported external links of a post: in its body, and its attached link
/// (`embed`, e.g. a MEGA folder posted as a link post).
pub fn post_links(p: &crate::sites::Post) -> Vec<String> {
    let mut out = find_links(p.html.as_deref().unwrap_or(""), &p.text);
    if let Some(c) = p.embed.as_ref().and_then(|e| canonical(&e.url)) {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

static ANCHOR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<a\b[^>]*?href\s*=\s*["']([^"']+)["'][^>]*>(.*?)</a>"#).unwrap()
});
static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());

/// The text of links to hosts that make up file names (catbox), by link:
/// often the file's real name or what it is ("Alt 4K"), which a file
/// filter can match on.
pub fn link_labels(html: &str) -> std::collections::HashMap<String, String> {
    link_texts(html, false)
}

/// The text of the post's links to files, by link: only for hosts that
/// make names up, or (`all`) for every file host.
pub fn link_texts(html: &str, all: bool) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    for c in ANCHOR.captures_iter(html) {
        let Some(link) = canonical(&c[1]) else {
            continue;
        };
        if !all && !detect(&link).is_some_and(|h| h.generated_names()) {
            continue;
        }
        let text = html_unescape(&TAG.replace_all(&c[2], " "))
            .replace("&nbsp;", " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if text.is_empty() || canonical(&text).is_some() || text.starts_with("http") {
            continue;
        }
        out.entry(link).or_insert(text);
    }
    out
}

pub(crate) fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&#x2F;", "/")
        .replace("&#47;", "/")
        .replace("&#x3D;", "=")
}

#[derive(Clone, Copy)]
pub enum ListingProgress {
    TryingPassword,
    Listing(usize),
}

#[cfg(test)]
pub async fn list(http: &Http, link: &str, passwords: &[String]) -> Result<Vec<ExtFile>> {
    list_with_progress(http, link, passwords, &|_| {}).await
}

/// The files behind a link, with optional UI updates for slow host listings.
pub async fn list_with_progress(
    http: &Http, link: &str, passwords: &[String],
    progress: &(dyn Fn(ListingProgress) + Sync),
) -> Result<Vec<ExtFile>> {
    let mut network = http.network.enter()?;
    network.run(async {
        guarded(list_inner(http, link, passwords, progress)).await
    }).await?
}

/// Runs a host lookup so that a panic in a host's client (the MEGA crate
/// has had asserts on bad data) becomes an error instead of leaving a
/// page or a download waiting forever.
async fn guarded<T>(fut: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    use futures_util::FutureExt;
    match std::panic::AssertUnwindSafe(fut).catch_unwind().await {
        Ok(r) => r,
        Err(p) => {
            let msg = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            log::warn!("file host lookup panicked: {msg}");
            Err(Error::other("the file host sent something unexpected"))
        }
    }
}

async fn list_inner(
    http: &Http, link: &str, passwords: &[String],
    progress: &(dyn Fn(ListingProgress) + Sync),
) -> Result<Vec<ExtFile>> {
    let host = detect(link).ok_or_else(|| Error::other("not a supported file host"))?;
    let files = match host {
        Host::Mega => mega_list(http, link, passwords, progress).await?,
        Host::GoogleDrive if gdrive_parts(link).is_some_and(|(folder, _, _)| folder) => {
            gdrive_folder(http, link, 0).await?
        }
        Host::Pixeldrain if link.contains("/l/") => pixeldrain_list(http, link).await?,
        Host::Pixeldrain => vec![pixeldrain_file(http, link).await?],
        Host::Filen => crate::filen::list(http, link).await?,
        Host::Gofile => gofile_list(http, link, passwords, progress).await?,
        h @ (Host::Mediafire
        | Host::Bunkr
        | Host::Krakenfiles
        | Host::Workupload
        | Host::FilesFm
        | Host::OneDrive
        | Host::CatboxCloud
        | Host::Webmshare
        | Host::Pixhost
        | Host::Pornhub
        | Host::Patreon) => crate::filehosts::list(http, h, link, passwords).await?,
        Host::Redgifs => {
            let (media, _) = redgifs_gif(http, link).await?;
            let (_, size) = probe(http, link).await?;
            // The media file's own name (`WideOverdueMammoth.mp4`): RedGifs
            // sends no Content-Disposition.
            let name = media
                .rsplit('/')
                .next()
                .and_then(|n| n.split(['?', '#']).next())
                .unwrap_or("redgifs.mp4")
                .to_string();
            vec![ExtFile {
                url: link.to_string(),
                name,
                size,
                host,
                sha256: None,
                md5: None,
                uploaded: None,
            }]
        }
        _ => {
            let (name, size) = probe(http, link).await?;
            vec![ExtFile {
                url: link.to_string(),
                name,
                size,
                host,
                sha256: None,
                md5: None,
                uploaded: None,
            }]
        }
    };
    Ok(files)
}

/// Whether two names may be the same file. A size match alone isn't proof:
/// it also needs the same name (ignoring case, separators and extension),
/// unless a host made its name up. Two different files are both kept;
/// a duplicate costs only a download, and the copies merge by SHA-256 once
/// on disk.
pub fn same_name(a: &str, b: &str) -> bool {
    fn norm(n: &str) -> String {
        let stem = n.rsplit_once('.').map_or(n, |(s, _)| s);
        stem.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    }
    let (a, b) = (norm(a), norm(b));
    !a.is_empty() && a == b
}

impl ExtFile {
    /// A file of the same size on `host` named `name` may be this one.
    pub fn may_be_same(&self, host: Host, name: &str) -> bool {
        self.host.generated_names() || host.generated_names() || same_name(&self.name, name)
    }
}

/// Keep one file per (hash, or size and name) when the same file is linked
/// on several hosts.
pub fn dedupe(mut files: Vec<ExtFile>) -> Vec<ExtFile> {
    files.sort_by_key(|f| f.host.rank());
    let mut out: Vec<ExtFile> = Vec::new();
    for f in files {
        // The same file: the same SHA-256 or MD5, or else the same size.
        let by_hash = out
            .iter()
            .position(|o| f.same_hash(o.sha256.as_deref(), o.md5.as_deref()));
        let same = match by_hash {
            Some(i) => out.get_mut(i),
            None => f.size.filter(|s| *s > 0).and_then(|s| {
                out.iter_mut()
                    .find(|o| o.size == Some(s) && f.may_be_same(o.host, &o.name))
            }),
        };
        if let Some(kept) = same {
            // The kept copy takes the real name when its host made one up.
            if kept.host.generated_names() && !f.host.generated_names() {
                kept.name = f.name;
            }
            continue;
        }
        if !out.iter().any(|o| o.url == f.url) {
            out.push(f);
        }
    }
    out
}

// ---- RedGifs ---------------------------------------------------------------------

const REDGIFS_WATCH: &str = "https://www.redgifs.com/watch/";

/// The id of a RedGifs link: watch pages, embeds (`/ifr/`), image pages
/// (`i.redgifs.com/i/`) and the media files themselves
/// (`media.redgifs.com/WideOverdueMammoth-mobile.mp4`). Ids are lower case
/// in the API; the media files use the capitalized form.
fn redgifs_id(url: &str) -> Option<String> {
    static PAGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)redgifs\.com/(?:watch|ifr|i)/([a-z]+)").unwrap());
    static MEDIA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)media\.redgifs\.com/([a-z]+)(?:-[a-z]+)?\.[a-z0-9]+").unwrap()
    });
    let c = PAGE.captures(url).or_else(|| MEDIA.captures(url))?;
    Some(c[1].to_ascii_lowercase())
}

/// A temporary API token. RedGifs ties it to the address and user agent
/// that asked for it, so it's always used with `http.client()`.
static REDGIFS_TOKEN: std::sync::Mutex<Option<(String, i64)>> = std::sync::Mutex::new(None);

async fn redgifs_token(http: &Http, fresh: bool) -> Result<String> {
    let now = crate::db::now();
    if !fresh {
        if let Some((t, until)) = REDGIFS_TOKEN.lock().unwrap().clone() {
            if until > now {
                return Ok(t);
            }
        }
    }
    let v: Value = http
        .client()
        .get("https://api.redgifs.com/v2/auth/temporary")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let t = v["token"]
        .as_str()
        .ok_or_else(|| Error::other("RedGifs gave no access token"))?
        .to_string();
    // Tokens last a day; renew well before that.
    *REDGIFS_TOKEN.lock().unwrap() = Some((t.clone(), now + 12 * 3600));
    Ok(t)
}

/// The best media file of a RedGifs link (the HD video, or the full
/// picture) and a picture for its tile.
async fn redgifs_gif(http: &Http, link: &str) -> Result<(String, Option<String>)> {
    let id = redgifs_id(link).ok_or_else(|| Error::other("not a RedGifs link"))?;
    let url = format!("https://api.redgifs.com/v2/gifs/{id}");
    let mut fresh = false;
    loop {
        let token = redgifs_token(http, fresh).await?;
        let resp = http.client().get(&url).bearer_auth(&token).send().await?;
        let status = resp.status().as_u16();
        if status == 401 && !fresh {
            fresh = true;
            continue;
        }
        if status == 404 || status == 410 {
            return Err(Error::other("removed from RedGifs"));
        }
        if !(200..300).contains(&status) {
            return Err(Error::Api {
                site: "RedGifs".into(),
                status,
                message: resp.text().await.unwrap_or_default(),
            });
        }
        let v: Value = resp.json().await?;
        let urls = &v["gif"]["urls"];
        let media = ["hd", "sd"]
            .iter()
            .find_map(|k| urls[*k].as_str())
            .ok_or_else(|| Error::other("RedGifs lists no file for this link"))?
            .to_string();
        let picture = ["poster", "thumbnail"]
            .iter()
            .find_map(|k| urls[*k].as_str())
            .map(str::to_string);
        return Ok((media, picture));
    }
}

/// A URL the viewer can play a RedGifs link from before it's downloaded.
pub async fn redgifs_media(http: &Http, link: &str) -> Result<String> {
    let mut network = http.network.enter()?;
    network.run(async {
        guarded(async { Ok(redgifs_gif(http, link).await?.0) }).await
    }).await?
}

/// The picture RedGifs keeps for a video (its poster frame).
pub async fn redgifs_picture(http: &Http, link: &str) -> Result<Option<Vec<u8>>> {
    let mut network = http.network.enter()?;
    network.run(async {
        let (media, picture) = redgifs_gif(http, link).await?;
        // For pictures the media file is the picture.
        let Some(url) = picture.or_else(|| (!media.ends_with(".mp4")).then_some(media)) else {
            return Ok(None);
        };
        let resp = http.dl_client().get(url).send().await?.error_for_status()?;
        Ok(Some(resp.bytes().await?.to_vec()))
    }).await?
}

// ---- Gofile ----------------------------------------------------------------------

const GOFILE_PAGE: &str = "https://gofile.io/d/";
const GOFILE_API: &str = "https://api.gofile.io";
pub const GOFILE: &str = "gofile";
const GOFILE_PREMIUM: &str = "Gofile requires a Premium API token for in-app downloads. Add it in Accounts, or open the original link in your browser.";

/// The content id of a Gofile link (`gofile.io/d/{id}`), and the file in
/// it when the link names one (`#{file id}`, as files are listed here).
fn gofile_parts(url: &str) -> Option<(String, Option<String>)> {
    static D: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)gofile\.io/d/([A-Za-z0-9-]+)(?:[^#]*#([A-Za-z0-9-]+))?").unwrap()
    });
    let c = D.captures(url)?;
    Some((c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())))
}

/// Gofile's API is called one request at a time, at least 5 seconds apart
/// by default (see Settings),
/// and not at all for a while after it asks to slow down (it blocks
/// addresses that keep going, for the browser too).
static GOFILE_GATE: tokio::sync::Mutex<Option<std::time::Instant>> =
    tokio::sync::Mutex::const_new(None);
/// Least seconds between requests (Settings), 5 unless changed.
static GOFILE_SPACING_SECS: AtomicU64 = AtomicU64::new(5);
/// Each wait adds up to this much at random, so requests aren't evenly spaced.
const GOFILE_JITTER_MS: u64 = 3000;

pub fn set_gofile_spacing(secs: u32) {
    GOFILE_SPACING_SECS.store(u64::from(secs.clamp(1, 600)), Ordering::Relaxed);
}

/// The wait before the next Gofile request: the set spacing plus 0-3 s.
fn gofile_spacing() -> std::time::Duration {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default());
    let jitter = h.finish() % (GOFILE_JITTER_MS + 1);
    std::time::Duration::from_millis(GOFILE_SPACING_SECS.load(Ordering::Relaxed) * 1000 + jitter)
}
/// Until when (unix time) Gofile isn't asked anything; and how long the
/// last such pause was, doubled each time it asks again.
static GOFILE_COOLDOWN_UNTIL: AtomicI64 = AtomicI64::new(0);
static GOFILE_COOLDOWN_LEN: AtomicI64 = AtomicI64::new(0);

/// Wait for a turn to call Gofile's API; held until the guard drops.
async fn gofile_turn() -> Result<tokio::sync::MutexGuard<'static, Option<std::time::Instant>>> {
    let mut g = GOFILE_GATE.lock().await;
    let until = GOFILE_COOLDOWN_UNTIL.load(Ordering::Relaxed);
    let now = crate::db::now();
    if until > now {
        return Err(Error::source_limit(
            Some((until - now) as u64),
            "Gofile asked The Argonaut to slow down; it's left alone for a while",
        ));
    }
    if let Some(t) = *g {
        let left = gofile_spacing().saturating_sub(t.elapsed());
        if !left.is_zero() {
            tokio::time::sleep(left).await;
        }
    }
    *g = Some(std::time::Instant::now());
    Ok(g)
}

/// Gofile asked to slow down: leave it alone for 15 minutes, then 30, 60,
/// up to 4 hours while it keeps asking.
fn gofile_back_off(retry_after: Option<u64>) -> Error {
    let len = GOFILE_COOLDOWN_LEN
        .load(Ordering::Relaxed)
        .saturating_mul(2)
        .clamp(900, 4 * 3600);
    let len = len.max(retry_after.unwrap_or(0).min(i64::MAX as u64) as i64);
    GOFILE_COOLDOWN_LEN.store(len, Ordering::Relaxed);
    GOFILE_COOLDOWN_UNTIL.store(crate::db::now().saturating_add(len), Ordering::Relaxed);
    Error::source_limit(Some(len as u64), "Gofile asked The Argonaut to slow down")
}

async fn gofile_api(
    http: &Http,
    path: &str,
    token: &str,
    query: &[(&str, String)],
) -> Result<Value> {
    let _turn = gofile_turn().await?;
    let resp = http
        .client()
        .get(format!("{GOFILE_API}/{path}"))
        .query(query)
        .bearer_auth(token)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    let status = resp.status().as_u16();
    let retry_after = crate::sources::retry_after(resp.headers());
    if status == 429 {
        return Err(gofile_back_off(retry_after));
    }
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    let reply = v["status"].as_str().unwrap_or("");
    if reply == "error-rateLimit" {
        return Err(gofile_back_off(retry_after));
    }
    if status == 403 && reply.is_empty() {
        return Err(gofile_back_off(retry_after));
    }
    if reply != "ok" || !(200..300).contains(&status) {
        return Err(if reply.is_empty() {
            if status == 401 {
                Error::other("Gofile rejected the API token. Check it in Accounts.")
            } else {
                Error::other(format!("Gofile returned HTTP {status}"))
            }
        } else {
            gofile_err(reply)
        });
    }
    GOFILE_COOLDOWN_LEN.store(0, Ordering::Relaxed);
    Ok(v)
}

fn gofile_token(http: &Http) -> Result<String> {
    http.host_session(GOFILE)
        .ok_or_else(|| Error::other(GOFILE_PREMIUM))
}

pub async fn gofile_login(http: &Http, token: &str) -> Result<String> {
    let mut network = http.network.enter()?;
    network.run(async {
        if token.is_empty()
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(Error::other("Enter the Gofile API token from your profile"));
        }
        let account = gofile_api(http, "accounts/getid", token, &[]).await?;
        if account["data"]["tier"] != "premium" {
            return Err(Error::other(GOFILE_PREMIUM));
        }
        Ok(account["data"]["email"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("Gofile Premium")
            .to_string())
    }).await?
}

/// Cache direct links against the account that actually listed them. After
/// logout or account changes another token cannot reuse a prior result.
static GOFILE_SEEN: LazyLock<std::sync::Mutex<HashMap<String, (Value, i64)>>> =
    LazyLock::new(Default::default);

fn gofile_seen_key(token: &str, id: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{}:{id}", hex::encode(Sha256::digest(token.as_bytes())))
}

fn gofile_remember(token: &str, files: &[Value]) {
    let now = crate::db::now();
    let mut m = GOFILE_SEEN.lock().unwrap();
    m.retain(|_, (_, at)| now - *at < 3600);
    for f in files {
        if let (Some(id), Some(_)) = (f["id"].as_str(), f["link"].as_str()) {
            m.insert(gofile_seen_key(token, id), (f.clone(), now));
        }
    }
}

fn gofile_seen(token: &str, id: &str) -> Option<Value> {
    let m = GOFILE_SEEN.lock().unwrap();
    m.get(&gofile_seen_key(token, id))
        .filter(|(_, at)| crate::db::now() - at < 1800)
        .map(|(v, _)| v.clone())
}

fn gofile_err(status: &str) -> Error {
    match status {
        "error-passwordRequired" | "error-passwordWrong" => Error::other(GOFILE_PASSWORD),
        "error-notFound" => Error::other("removed from Gofile"),
        "error-notPremium" => Error::other(GOFILE_PREMIUM),
        "error-token" | "error-wrongToken" => {
            Error::other("Gofile rejected the API token. Check it in Accounts.")
        }
        s => Error::other(format!("Gofile: {s}")),
    }
}

const GOFILE_PASSWORD: &str = "this Gofile link has a password";
const GOFILE_PASSWORD_MISMATCH: &str =
    "this Gofile link has a password, and none of the post's passwords open it";

/// Older versions cached provider statuses verbatim before recognizing them as challenges.
pub(crate) fn gofile_cached_password_error(message: &str) -> bool {
    matches!(message, GOFILE_PASSWORD | GOFILE_PASSWORD_MISMATCH |
        "Gofile: error-passwordRequired" | "Gofile: error-passwordWrong")
}

fn gofile_needs_password(e: &Error) -> bool {
    matches!(e, Error::Other(m) if m == GOFILE_PASSWORD)
}

/// What Gofile takes for a password: its SHA-256, in hex.
fn gofile_password_hash(password: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(password.as_bytes()))
}

/// One content of the link `code` (the link's folder, or a folder or file
/// in it). A passworded link is opened with the password that opened it
/// before, else with each of `passwords` (the post's) until one works;
/// that one is kept for later listings and downloads. Subfolders and files
/// take their link's password.
async fn gofile_open(
    http: &Http,
    code: &str,
    id: &str,
    page: u32,
    passwords: &[String],
    progress: &(dyn Fn(ListingProgress) + Sync),
) -> Result<(Value, u32)> {
    let known = http.link_password(&gofile_key(code));
    if known.is_some() && id == code && page == 1 {
        progress(ListingProgress::TryingPassword);
    }
    match gofile_content(http, id, page, known.as_deref()).await {
        Err(e) if gofile_needs_password(&e) => {}
        r => return r,
    }
    let mut tried: Vec<String> = known.into_iter().collect();
    for pw in passwords {
        let hash = gofile_password_hash(pw);
        if pw.trim().is_empty() || tried.contains(&hash) {
            continue;
        }
        progress(ListingProgress::TryingPassword);
        match gofile_content(http, id, page, Some(&hash)).await {
            Err(e) if gofile_needs_password(&e) => tried.push(hash),
            r => {
                if r.is_ok() {
                    log::info!("Gofile link {code}: opened with a password from the post");
                    http.set_link_password(&gofile_key(code), &hash);
                }
                return r;
            }
        }
    }
    Err(Error::other(if passwords.is_empty() {
        GOFILE_PASSWORD
    } else {
        GOFILE_PASSWORD_MISMATCH
    }))
}

/// The key a Gofile link's password is kept under.
fn gofile_key(code: &str) -> String {
    format!("gofile:{code}")
}

/// One content (folder or file) with its children, retrying once with a
/// new account and secret when Gofile turns the old ones down.
async fn gofile_content(
    http: &Http,
    id: &str,
    page: u32,
    password: Option<&str>,
) -> Result<(Value, u32)> {
    let token = gofile_token(http)?;
    // IDs come either from a share URL or from Gofile's folder data.
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(Error::other("Gofile gave an invalid file or folder ID"));
    }
    let mut query = vec![
        ("page", page.to_string()),
        ("pageSize", "100".to_string()),
        ("maxdepth", "6".to_string()),
        ("sortField", "name".to_string()),
        ("sortDirection", "1".to_string()),
    ];
    if let Some(pw) = password {
        query.push(("password", pw.to_string()));
    }
    let v = gofile_api(http, &format!("contents/{id}"), &token, &query).await?;
    let data = v["data"].clone();
    if let Some(err) = gofile_data_access_error(&data) {
        return Err(err);
    }
    match data["type"].as_str() {
        Some("file") => gofile_remember(&token, std::slice::from_ref(&data)),
        Some("folder") => {
            let mut kids = gofile_kids(&data);
            let mut files = Vec::new();
            while let Some(k) = kids.pop() {
                match k["type"].as_str() {
                    Some("folder") if k["canAccess"] != false => kids.extend(gofile_kids(&k)),
                    Some("file") => files.push(k),
                    _ => {}
                }
            }
            gofile_remember(&token, &files);
        }
        _ => {
            return Err(Error::other(
                "Gofile did not return file or folder metadata",
            ))
        }
    }
    let pages = v["metadata"]["totalPages"].as_u64().unwrap_or(1).min(20) as u32;
    Ok((data, pages))
}

/// Successful API envelopes can still report a password challenge in data.
fn gofile_data_access_error(data: &Value) -> Option<Error> {
    if matches!(
        data["passwordStatus"].as_str(),
        Some("passwordRequired" | "passwordWrong")
    ) || (data["canAccess"] == false && data["password"] == true)
    {
        return Some(Error::other(GOFILE_PASSWORD));
    }
    (data["canAccess"] == false).then(|| {
        Error::other(if data["expire"].is_number() {
            "this Gofile link has expired"
        } else {
            "this Gofile link isn't public"
        })
    })
}

/// The children of a folder, every page of them.
async fn gofile_children(
    http: &Http,
    code: &str,
    id: &str,
    passwords: &[String],
    progress: &(dyn Fn(ListingProgress) + Sync),
    listed: usize,
) -> Result<(Value, Vec<Value>)> {
    let (first, pages) = gofile_open(http, code, id, 1, passwords, progress).await?;
    progress(ListingProgress::Listing(listed));
    let mut kids: Vec<Value> = gofile_kids(&first);
    for page in 2..=pages.min(20) {
        let (more, _) = gofile_open(http, code, id, page, passwords, progress).await?;
        progress(ListingProgress::Listing(listed));
        kids.extend(gofile_kids(&more));
    }
    Ok((first, kids))
}

fn gofile_kids(data: &Value) -> Vec<Value> {
    let mut kids: Vec<Value> = data["children"]
        .as_object()
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default();
    kids.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });
    kids
}

fn gofile_file(code: &str, f: &Value) -> Option<ExtFile> {
    Some(ExtFile {
        url: format!("{GOFILE_PAGE}{code}#{}", f["id"].as_str()?),
        name: f["name"].as_str()?.to_string(),
        size: f["size"].as_i64(),
        host: Host::Gofile,
        sha256: None,
        md5: md5_hex(&f["md5"]),
        uploaded: date_value(&f["createTime"]),
    })
}

/// The files of a Gofile link: a folder (with its subfolders, a few levels
/// deep) or one file. `passwords` are the post's, for a passworded link.
async fn gofile_list(
    http: &Http, link: &str, passwords: &[String],
    progress: &(dyn Fn(ListingProgress) + Sync),
) -> Result<Vec<ExtFile>> {
    let (id, file) = gofile_parts(link).ok_or_else(|| Error::other("not a Gofile link"))?;
    if let Some(f) = file {
        let (data, _) = gofile_open(http, &id, &f, 1, passwords, progress).await?;
        return Ok(gofile_file(&id, &data).into_iter().collect());
    }
    gofile_walk(&id, |folder, listed| {
        let code = id.as_str();
        async move { gofile_children(http, code, &folder, passwords, progress, listed).await }
    })
    .await
}

async fn gofile_walk<F, Fut>(code: &str, mut children: F) -> Result<Vec<ExtFile>>
where
    F: FnMut(String, usize) -> Fut,
    Fut: std::future::Future<Output = Result<(Value, Vec<Value>)>>,
{
    let mut out = Vec::new();
    let mut seen_files = std::collections::HashSet::new();
    let mut seen_folders = std::collections::HashSet::new();
    let mut folders = vec![(code.to_string(), 0u8, None)];
    const MAX_FILES: usize = 1000;
    const MAX_FOLDERS: usize = 100;
    while let Some((folder, depth, embedded)) = folders.pop() {
        if !seen_folders.insert(folder.clone()) {
            continue;
        }
        if seen_folders.len() > MAX_FOLDERS {
            return Err(Error::other(
                "Gofile folder listing exceeded 100 folders; open a subfolder separately",
            ));
        }
        let (data, kids) = match embedded {
            Some(data) => {
                let kids = gofile_kids(&data);
                (data, kids)
            }
            None => children(folder, out.len()).await?,
        };
        let entries = if data["type"] == "file" {
            vec![data]
        } else {
            kids
        };
        for k in entries {
            match k["type"].as_str() {
                Some("folder") if depth < 5 => {
                    if let Some(sub) = k["id"].as_str() {
                        // Only trust an inlined folder known to be complete.
                        // Missing/truncated children are paged normally.
                        let embedded = k["children"]
                            .as_object()
                            .filter(|kids| {
                                k["canAccess"] != false
                                    && k["childrenCount"].as_u64() == Some(kids.len() as u64)
                            })
                            .map(|_| k.clone());
                        folders.push((sub.to_string(), depth + 1, embedded));
                    }
                }
                Some("file") => {
                    if let Some(file) = gofile_file(code, &k) {
                        if seen_files.insert(file.url.clone()) {
                            out.push(file);
                            if out.len() == MAX_FILES {
                                return Ok(out);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

/// A file's download URL and the account token its server wants as a
/// cookie (the listing's own account).
async fn gofile_direct(http: &Http, link: &str) -> Result<(String, String, Option<u64>)> {
    let (id, file) = gofile_parts(link).ok_or_else(|| Error::other("not a Gofile link"))?;
    let token = gofile_token(http)?;
    let seen = file.as_deref().and_then(|id| gofile_seen(&token, id));
    let data = match seen {
        Some(f) => f,
        None => {
            gofile_open(http, &id, file.as_deref().unwrap_or(&id), 1, &[], &|_| {})
                .await?
                .0
        }
    };
    let f = if data["type"] == "file" {
        data
    } else {
        // A folder link with one file in it.
        let kids: Vec<Value> = gofile_kids(&data)
            .into_iter()
            .filter(|k| k["type"] == "file")
            .collect();
        match <[Value; 1]>::try_from(kids) {
            Ok([k]) => k,
            Err(_) => return Err(Error::other("Gofile: the file isn't in that link any more")),
        }
    };
    if f["isFrozen"] == true {
        return Err(Error::other(
            "in Gofile's cold storage: only Premium accounts can get it back",
        ));
    }
    if f["overloaded"] == true {
        return Err(Error::source_limit(
            Some(600),
            "Gofile's file server is overloaded",
        ));
    }
    let url = f["link"]
        .as_str()
        .and_then(gofile_download_link)
        .ok_or_else(|| Error::other("Gofile gave no valid download link"))?;
    if gofile_token(http)? != token {
        return Err(Error::other("Gofile account changed; retry the download"));
    }
    Ok((url.into(), token, f["size"].as_u64()))
}

fn gofile_download_link(link: &str) -> Option<&str> {
    let url = url::Url::parse(link).ok()?;
    // The account token must never leave Gofile's HTTPS hosts.
    (url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.host_str().is_some_and(|h| h.ends_with(".gofile.io"))
        && url.path().starts_with("/download/"))
    .then_some(link)
}

// ---- downloading ---------------------------------------------------------------

/// MEGA decryption state for one file.
#[derive(Clone)]
pub struct MegaKey {
    key: [u8; 16],
    iv: [u8; 8],
}

impl MegaKey {
    /// A decryptor positioned at byte `offset` of the file.
    pub fn at(&self, offset: u64) -> ctr::Ctr128BE<aes::Aes128> {
        let mut iv = [0u8; 16];
        iv[..8].copy_from_slice(&self.iv);
        let mut c = ctr::Ctr128BE::<aes::Aes128>::new((&self.key).into(), (&iv).into());
        c.seek(offset);
        c
    }
}

pub fn decrypt(c: &mut ctr::Ctr128BE<aes::Aes128>, buf: &mut [u8]) {
    c.apply_keystream(buf);
}

/// Where to fetch a file right now.
pub struct Source {
    pub url: String,
    pub size: Option<u64>,
    /// MEGA uses a path range (`/{start}-{end}`) and decrypts at that offset.
    pub mega: Option<MegaKey>,
    /// Pixeldrain: the account's API key, so the download uses its plan.
    pub api_key: Option<String>,
    /// Extra headers the file server wants (Gofile's account cookie, a
    /// Referer).
    pub headers: Vec<(&'static str, String)>,
}

impl Source {
    pub(crate) fn plain(url: String) -> Self {
        Self { url, size: None, mega: None, api_key: None, headers: Vec::new() }
    }

    pub fn request(&self, http: &Http, start: u64) -> reqwest::RequestBuilder {
        let mut req = self.request_unauthed(http, start);
        for (k, v) in &self.headers {
            req = req.header(*k, v);
        }
        match &self.api_key {
            Some(k) => req.basic_auth("", Some(k)),
            None => req,
        }
    }

    fn request_unauthed(&self, http: &Http, start: u64) -> reqwest::RequestBuilder {
        if self.mega.is_some() {
            let end = self
                .size
                .map(|s| s.saturating_sub(1))
                .map(|e| e.to_string())
                .unwrap_or_default();
            http.dl_client().get(format!("{}/{start}-{end}", self.url))
        } else {
            let req = http.dl_client().get(&self.url);
            if start > 0 {
                req.header(RANGE, format!("bytes={start}-"))
            } else {
                req
            }
        }
    }
}

/// A fresh direct download for an external file link.
pub async fn source(http: &Http, link: &str) -> Result<Source> {
    source_with_passwords(http, link, &[]).await
}

pub(crate) async fn source_with_passwords(
    http: &Http,
    link: &str,
    passwords: &[String],
) -> Result<Source> {
    let mut network = http.network.enter()?;
    network.run(async {
        guarded(source_inner(http, link, passwords)).await
    }).await?
}

async fn source_inner(http: &Http, link: &str, passwords: &[String]) -> Result<Source> {
    let host = detect(link).ok_or_else(|| Error::other("not a supported file host"))?;
    Ok(match host {
        Host::Mega => mega_source(http, link, passwords).await?,
        Host::GoogleDrive => Source::plain(gdrive_download_url(http, link).await?),
        Host::Catbox => Source::plain(link.to_string()),
        Host::Pixeldrain => {
            let id = link.rsplit('/').next().unwrap_or_default();
            Source {
                api_key: http.host_session(PIXELDRAIN),
                ..Source::plain(format!("https://pixeldrain.com/api/file/{id}?download"))
            }
        }
        Host::Dropbox => Source::plain(dropbox_direct(link)),
        Host::Redgifs => Source::plain(redgifs_gif(http, link).await?.0),
        Host::Gofile => {
            let (url, token, size) = gofile_direct(http, link).await?;
            Source {
                size,
                headers: vec![("Cookie", format!("accountToken={token}"))],
                ..Source::plain(url)
            }
        }
        Host::Filen => return Err(Error::other("Filen files need the chunk downloader")),
        h => crate::filehosts::source(http, h, link).await?,
    })
}

// ---- probing plain hosts ---------------------------------------------------------

/// Name and size of a single-file link, from the first byte of the download.
async fn probe(http: &Http, link: &str) -> Result<(String, Option<i64>)> {
    let src = source(http, link).await?;
    let resp = src
        .request(http, 0)
        .header(RANGE, "bytes=0-0")
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(Error::Api {
            site: detect(link).map(|h| h.label()).unwrap_or("host").into(),
            status: status.as_u16(),
            message: status.to_string(),
        });
    }
    let h = resp.headers();
    if h.get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.starts_with("text/html"))
    {
        return Err(Error::other("the host showed a web page instead of the file (not shared publicly, removed, or over its download limit)"));
    }
    let size = h
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit('/').next())
        .and_then(|n| n.trim().parse::<i64>().ok())
        .or_else(|| {
            (status.as_u16() == 200)
                .then(|| resp.content_length().map(|l| l as i64))
                .flatten()
        });
    let name = h
        .get(CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(disposition_name)
        .unwrap_or_else(|| {
            let last = resp.url().path().rsplit('/').next().unwrap_or("file");
            urlencoding::decode(last)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| last.to_string())
        });
    Ok((name, size))
}

/// File name from a Content-Disposition header (RFC 5987 `filename*` first).
pub fn disposition_name(v: &str) -> Option<String> {
    for part in v.split(';').map(str::trim) {
        if let Some(enc) = part.strip_prefix("filename*=") {
            let enc = enc.trim_matches('"');
            let raw = enc.split_once("''").map_or(enc, |(_, r)| r);
            if let Ok(n) = urlencoding::decode(raw) {
                return Some(n.into_owned());
            }
        }
    }
    v.split(';')
        .map(str::trim)
        .find_map(|p| p.strip_prefix("filename="))
        .map(|n| n.trim_matches('"').to_string())
        .filter(|n| !n.is_empty())
}

// ---- Google Drive ------------------------------------------------------------------

/// The resource key is part of the authorization of a public shared link;
/// stripping it breaks links subject to Google's security update.
fn gdrive_parts(link: &str) -> Option<(bool, String, Option<String>)> {
    let url = url::Url::parse(link).ok()?;
    let path: Vec<_> = url.path_segments()?.collect();
    let query_id = || {
        url.query_pairs()
            .find(|(k, _)| k == "id")
            .map(|(_, v)| v.into_owned())
    };
    let (folder, id) = match path.as_slice() {
        ["file", "d", id, ..] | ["file", "u", _, "d", id, ..] => (false, id.to_string()),
        ["drive", "folders", id, ..]
        | ["drive", "u", _, "folders", id, ..]
        | ["folders", id, ..] => (true, id.to_string()),
        ["open" | "uc" | "download"] => (false, query_id()?),
        ["embeddedfolderview"] => (true, query_id()?),
        _ => return None,
    };
    let valid = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    };
    if id.len() < 10 || !valid(&id) {
        return None;
    }
    let key = url
        .query_pairs()
        .find(|(k, _)| k.eq_ignore_ascii_case("resourcekey"))
        .map(|(_, v)| v.into_owned())
        .filter(|k| valid(k));
    Some((folder, id, key))
}

fn gdrive_with_key(url: &str, key: Option<&str>) -> String {
    match key {
        Some(key) => {
            let mut url = url::Url::parse(url).expect("fixed Google Drive URL");
            url.query_pairs_mut().append_pair("resourcekey", key);
            url.to_string()
        }
        None => url.to_string(),
    }
}

fn gdrive_availability(resp: &reqwest::Response) -> Result<()> {
    match resp.status().as_u16() {
        429 | 509 => Err(Error::source_limit(crate::sources::retry_after(resp.headers()),
            "Google Drive asked The Argonaut to wait before trying again")),
        401 | 403 | 404 => Err(Error::other(
            "Google Drive didn't give access to this file or folder. Check the original link in your browser.",
        )),
        _ => {
            resp.error_for_status_ref()?;
            Ok(())
        }
    }
}

/// Ask for a single byte. Follow a confirmation form only when Drive
/// provides one and it still points at the same file's download endpoint.
async fn gdrive_download_url(http: &Http, link: &str) -> Result<String> {
    let (folder, id, key) =
        gdrive_parts(link).ok_or_else(|| Error::other("not a Google Drive file link"))?;
    if folder {
        return Err(Error::other(
            "a Google Drive folder must be listed before downloading",
        ));
    }
    let url = gdrive_with_key(
        &format!("https://drive.usercontent.google.com/download?id={id}&export=download"),
        key.as_deref(),
    );
    let resp = http
        .dl_client()
        .get(&url)
        .header(RANGE, "bytes=0-0")
        .send()
        .await?;
    gdrive_availability(&resp)?;
    let html = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.starts_with("text/html"));
    if !html {
        return Ok(url);
    }
    if resp.url().host_str() != Some("drive.usercontent.google.com") {
        return Err(Error::other(
            "Google Drive didn't return a public download; open the original link to check access",
        ));
    }
    let page = resp.text().await?;
    match gdrive_form_url(&page, &id, key.as_deref()) {
        Some(u) => Ok(u),
        None if page.contains("Quota exceeded") || page.contains("download quota") => Err(
            Error::source_limit(None, "Google Drive: this file's download quota is used up for now")
        ),
        None => Err(Error::other(
            "Google Drive didn't give the file. Check whether the original link allows public downloads.",
        )),
    }
}

fn gdrive_form_url(page: &str, id: &str, key: Option<&str>) -> Option<String> {
    let form = crate::filehosts::page_form(page, "download-form")?;
    let mut url = url::Url::parse("https://drive.usercontent.google.com/download")
        .ok()?
        .join(&form.action?)
        .ok()?;
    if form.post
        || url.scheme() != "https"
        || url.host_str() != Some("drive.usercontent.google.com")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.path() != "/download"
        || url.query().is_some()
        || url.fragment().is_some()
        || !form
            .fields
            .iter()
            .any(|(k, v)| k == "confirm" && !v.is_empty())
        || !form.fields.iter().any(|(k, v)| k == "id" && v == id)
    {
        return None;
    }
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("id", id);
        for (k, v) in form.fields {
            if matches!(k.as_str(), "export" | "confirm" | "uuid") {
                query.append_pair(&k, &v);
            }
        }
        if let Some(key) = key {
            query.append_pair("resourcekey", key);
        }
    }
    Some(url.to_string())
}

/// Files of a public Drive folder (and its subfolders, a few levels deep).
fn gdrive_folder<'a>(
    http: &'a Http,
    link: &'a str,
    depth: u8,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<ExtFile>>> + Send + 'a>> {
    Box::pin(async move {
        let (folder, id, key) =
            gdrive_parts(link).ok_or_else(|| Error::other("not a Google Drive folder link"))?;
        if !folder {
            return Err(Error::other("not a Google Drive folder link"));
        }
        let url = gdrive_with_key(
            &format!("https://drive.google.com/embeddedfolderview?id={id}"),
            key.as_deref(),
        );
        let resp = http.client().get(&url).send().await?;
        gdrive_availability(&resp)?;
        if resp.url().host_str() != Some("drive.google.com") {
            return Err(Error::other("Google Drive requires access to this folder; open the original link to check sharing"));
        }
        let page = resp.text().await?;
        let entries = gdrive_folder_entries(&page);
        if entries.is_empty() && !page.contains("flip-entries") {
            return Err(Error::other(
                "Google Drive didn't return a public folder listing; check the original link",
            ));
        }
        let mut out = Vec::new();
        for (folder, url, name) in entries {
            if folder {
                if depth < 3 {
                    out.extend(gdrive_folder(http, &url, depth + 1).await?);
                }
            } else {
                out.push(ExtFile {
                    url,
                    name,
                    size: None,
                    host: Host::GoogleDrive,
                    sha256: None,
                    md5: None,
                    uploaded: None,
                });
            }
        }
        Ok(out)
    })
}

/// Keep each entry's own key (a child may require a different one).
fn gdrive_folder_entries(page: &str) -> Vec<(bool, String, String)> {
    static TITLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)class=["'][^"']*\bflip-entry-title\b[^"']*["'][^>]*>([^<]+)<"#).unwrap()
    });
    let base = url::Url::parse("https://drive.google.com/").expect("fixed Google Drive URL");
    let mut seen = std::collections::HashSet::new();
    ANCHOR
        .captures_iter(page)
        .filter_map(|c| {
            let href = base.join(&html_unescape(&c[1])).ok()?;
            let url = canonical(href.as_str())?;
            let (folder, _, _) = (detect(&url) == Some(Host::GoogleDrive))
                .then(|| gdrive_parts(&url))
                .flatten()?;
            let title = TITLE.captures(&c[2])?;
            let name = html_unescape(title[1].trim());
            if name.is_empty() || !seen.insert(url.clone()) {
                return None;
            }
            Some((folder, url, name))
        })
        .collect()
}

// ---- pixeldrain / Dropbox --------------------------------------------------------

async fn pixeldrain_list(http: &Http, link: &str) -> Result<Vec<ExtFile>> {
    let id = link.rsplit('/').next().unwrap_or_default();
    let v: Value = pixeldrain_get(http, &format!("https://pixeldrain.com/api/list/{id}"), None)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(v["files"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|f| {
                    Some(ExtFile {
                        url: format!("https://pixeldrain.com/u/{}", f["id"].as_str()?),
                        name: f["name"].as_str()?.to_string(),
                        size: f["size"].as_i64(),
                        host: Host::Pixeldrain,
                        sha256: sha256_hex(&f["hash_sha256"]),
                        md5: None,
                        uploaded: date_value(&f["date_upload"]),
                    })
                })
                .collect()
        })
        .unwrap_or_default())
}

/// A single Pixeldrain file, from its info (which has the file's SHA-256).
async fn pixeldrain_file(http: &Http, link: &str) -> Result<ExtFile> {
    let id = link
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let resp = pixeldrain_get(
        http,
        &format!("https://pixeldrain.com/api/file/{id}/info"),
        None,
    )
    .send()
    .await?;
    if resp.status().as_u16() == 404 {
        return Err(Error::other("the file was removed from Pixeldrain"));
    }
    let f: Value = resp.error_for_status()?.json().await?;
    Ok(ExtFile {
        url: format!("https://pixeldrain.com/u/{id}"),
        name: f["name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .unwrap_or(id)
            .to_string(),
        size: f["size"].as_i64(),
        host: Host::Pixeldrain,
        sha256: sha256_hex(&f["hash_sha256"]),
        md5: None,
        uploaded: date_value(&f["date_upload"]),
    })
}

/// A SHA-256 a host sent, as lower-case hex (anything else is ignored).
pub(crate) fn sha256_hex(v: &Value) -> Option<String> {
    hex_of_len(v, 64)
}

/// An MD5 a host sent, as lower-case hex (anything else is ignored).
pub(crate) fn md5_hex(v: &Value) -> Option<String> {
    hex_of_len(v, 32)
}

fn hex_of_len(v: &Value, len: usize) -> Option<String> {
    v.as_str()
        .filter(|h| h.len() == len && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
}

impl ExtFile {
    /// The same file as `o` by a hash both hosts gave.
    pub fn same_hash(&self, sha256: Option<&str>, md5: Option<&str>) -> bool {
        let eq = |a: Option<&str>, b: Option<&str>| {
            a.zip(b).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        };
        eq(self.sha256.as_deref(), sha256) || eq(self.md5.as_deref(), md5)
    }
}

/// Host key for the Pixeldrain API key in `host_accounts`.
pub const PIXELDRAIN: &str = "pixeldrain";

fn pixeldrain_get(http: &Http, url: &str, key: Option<&str>) -> reqwest::RequestBuilder {
    let req = http.client().get(url);
    match key
        .map(str::to_string)
        .or_else(|| http.host_session(PIXELDRAIN))
    {
        Some(k) => req.basic_auth("", Some(k)),
        None => req,
    }
}

/// Checks a Pixeldrain API key; returns the account's user name.
pub async fn pixeldrain_login(http: &Http, key: &str) -> Result<String> {
    let mut network = http.network.enter()?;
    network.run(async {
        let v = pixeldrain_user(http, key.trim()).await?;
        Ok(v["username"]
            .as_str()
            .unwrap_or("Pixeldrain account")
            .to_string())
    }).await?
}

async fn pixeldrain_user(http: &Http, key: &str) -> Result<Value> {
    let resp = pixeldrain_get(http, "https://pixeldrain.com/api/user", Some(key))
        .send()
        .await?;
    let status = resp.status();
    crate::logins::check_temporary_response("Pixeldrain", status.as_u16())?;
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(Error::other(match v["value"].as_str() {
            Some("authentication_failed") => {
                "Pixeldrain: the API key is wrong, revoked or expired".to_string()
            }
            _ => format!(
                "Pixeldrain: {}",
                v["message"].as_str().unwrap_or(status.as_str())
            ),
        }));
    }
    Ok(v)
}

pub async fn pixeldrain_quota(http: &Http, key: &str) -> Result<HostQuota> {
    let mut network = http.network.enter()?;
    network.run(async {
        let v = pixeldrain_user(http, key).await?;
        let sub = &v["subscription"];
        let plan = sub["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("Free")
            .to_string();
        let limit = sub["monthly_transfer_cap"]
            .as_u64()
            .or_else(|| v["monthly_transfer_cap"].as_u64())
            .filter(|&n| n > 0);
        let used = v["monthly_transfer_used"].as_u64();
        let credit = v["balance_micro_eur"]
            .as_i64()
            .map(|m| format!("€{:.2} credit", m as f64 / 1_000_000.0));
        Ok(HostQuota {
            plan,
            used: limit.and(used),
            limit,
            note: credit,
        })
    }).await?
}

fn dropbox_direct(link: &str) -> String {
    let (base, query) = link.split_once('?').unwrap_or((link, ""));
    let mut params: Vec<&str> = query
        .split('&')
        .filter(|p| !p.is_empty() && !p.starts_with("dl="))
        .collect();
    params.push("dl=1");
    format!("{base}?{}", params.join("&"))
}

// ---- MEGA ------------------------------------------------------------------------

fn mega_client(http: &Http) -> Result<mega::Client> {
    // The defaults (10 retries, 10 s each) can hold a post up for minutes
    // when MEGA is slow or rate-limiting.
    mega::Client::builder()
        .max_retries(4)
        .max_retry_delay(std::time::Duration::from_secs(3))
        .timeout(Some(std::time::Duration::from_secs(15)))
        .build(http.client().clone())
        .map_err(|e| Error::other(format!("MEGA: {e}")))
}

const MEGA_PROTECTED: &str = "https://mega.nz/#P!";

pub(crate) fn mega_is_protected(link: &str) -> bool {
    link.starts_with(MEGA_PROTECTED)
}

/// The protected base64 envelope, followed by a StashDDL-only child
/// selector when a folder listing made this link. The unlocked URL is
/// never used as a MediaFile's URL.
fn mega_protected_parts(fragment: &str) -> Option<(&str, Option<&str>)> {
    let fragment = fragment.strip_prefix("#P!")?;
    let (payload, child) = match fragment.split_once("/file/") {
        Some((payload, child)) => (payload, Some(child)),
        None => (fragment, None),
    };
    let valid = |text: &str| {
        text.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    (matches!(payload.len(), 118 | 139)
        && valid(payload)
        && child.is_none_or(|id| id.len() == 8 && valid(id)))
    .then_some((payload, child))
}

/// (link to fetch nodes with, the file's handle inside a folder link)
fn mega_parts(link: &str) -> (String, Option<String>) {
    if let Some((payload, child)) = link
        .strip_prefix("https://mega.nz/")
        .and_then(mega_protected_parts)
    {
        return (
            format!("{MEGA_PROTECTED}{payload}"),
            child.map(str::to_owned),
        );
    }
    // https://mega.nz/folder/ROOT#KEY/file/CHILD
    match link.split_once('#') {
        Some((head, frag)) if head.contains("/folder/") => match frag.split_once("/file/") {
            Some((key, child)) => (
                format!("{head}#{key}"),
                Some(child.split(['/', '?']).next().unwrap_or(child).to_string()),
            ),
            None => (link.to_string(), None),
        },
        _ => (link.to_string(), None),
    }
}

fn mega_err(e: mega::Error) -> Error {
    Error::other(format!("MEGA: {e}"))
}

/// Try provided passwords locally. Only a matching password gets one API
/// request, and an API error never causes more password attempts.
async fn mega_nodes(
    client: &mega::Client,
    root: &str,
    passwords: &[String],
) -> Result<(mega::Nodes, bool)> {
    if !mega_is_protected(root) {
        return Ok((
            client.fetch_public_nodes(root).await.map_err(mega_err)?,
            root.contains("/folder/"),
        ));
    }
    if passwords.is_empty() {
        return Err(Error::other("MEGA: this share needs its link password"));
    }
    let root = root.to_owned();
    let passwords = passwords.to_vec();
    let unlocked = tokio::task::spawn_blocking(move || {
        let mut tried = std::collections::HashSet::new();
        for supplied in &passwords {
            if supplied.is_empty() || !tried.insert(supplied) {
                continue;
            }
            match mega::ProtectedLink::unlock(&root, supplied) {
                Ok(unlocked) => return Ok(unlocked),
                Err(mega::Error::HmacMismatch { .. }) => {}
                Err(e) => return Err(mega_err(e)),
            }
        }
        Err(Error::other(
            "MEGA: none of the post’s passwords unlocked this share",
        ))
    })
    .await
    .map_err(|_| Error::other("MEGA: could not check the link password"))??;
    let folder = unlocked.is_folder();
    Ok((
        client
            .fetch_unlocked_nodes(&unlocked)
            .await
            .map_err(mega_err)?,
        folder,
    ))
}

fn mega_file_url(root: &str, folder: bool, child: &str) -> String {
    if folder {
        format!("{root}/file/{child}")
    } else {
        root.to_owned()
    }
}

async fn mega_list(
    http: &Http,
    link: &str,
    passwords: &[String],
    progress: &(dyn Fn(ListingProgress) + Sync),
) -> Result<Vec<ExtFile>> {
    let client = mega_client(http)?;
    let (root, child) = mega_parts(link);
    if mega_is_protected(&root) && passwords.iter().any(|pw| !pw.is_empty()) {
        progress(ListingProgress::TryingPassword);
    }
    let (nodes, folder) = mega_nodes(&client, &root, passwords).await?;
    if child.is_some() && !folder {
        return Err(Error::other("MEGA: this file link has no folder children"));
    }
    progress(ListingProgress::Listing(0));
    let mut out = Vec::new();
    for n in nodes.iter().filter(|n| n.kind() == mega::NodeKind::File) {
        if child.as_deref().is_some_and(|c| c != n.handle()) {
            continue;
        }
        let url = mega_file_url(&root, folder, n.handle());
        out.push(ExtFile {
            url,
            name: n.name().to_string(),
            size: Some(n.size() as i64),
            host: Host::Mega,
            sha256: None,
            md5: None,
            uploaded: n.created_at().map(|d| d.timestamp()),
        });
        if out.len() >= 1000 {
            break;
        }
    }
    Ok(out)
}

async fn mega_source(http: &Http, link: &str, passwords: &[String]) -> Result<Source> {
    let client = mega_client(http)?;
    let (root, child) = mega_parts(link);
    let (nodes, folder) = mega_nodes(&client, &root, passwords).await?;
    let node = match &child {
        Some(c) if folder => nodes
            .get_node_by_handle(c)
            .filter(|n| n.kind() == mega::NodeKind::File),
        Some(_) => None,
        None => nodes.iter().find(|n| n.kind() == mega::NodeKind::File),
    }
    .ok_or_else(|| Error::other("MEGA: the file isn't in that link any more"))?;
    // Ask for a download URL the way MEGA's web client does.
    let (body, query) = match node.download_id() {
        Some(d) if d != node.handle() => (
            serde_json::json!([{"a": "g", "g": 1, "ssl": 2, "n": node.handle()}]),
            format!("&n={d}"),
        ),
        _ => (
            serde_json::json!([{"a": "g", "g": 1, "ssl": 2, "p": node.handle()}]),
            String::new(),
        ),
    };
    // Logged in, the download counts against the account's transfer quota
    // (much larger on paid plans) instead of only this IP address's.
    let sid = http.host_session(MEGA);
    let mut first = mega_request(http, &body, &query, sid.as_deref()).await?;
    if sid.is_some() && first.as_i64() == Some(ESID) {
        // The session ended (logged out elsewhere, or expired): carry on
        // without it rather than fail the download, and log in again.
        crate::logins::lost(crate::logins::HOST, MEGA);
        first = mega_request(http, &body, &query, None).await?;
    }
    match first.as_i64() {
        // Transfer quota used up: every MEGA file waits.
        Some(-17) => {
            return Err(Error::source_limit(
                None,
                "MEGA's download quota is used up for now",
            ))
        }
        Some(-3) => return Err(Error::source_limit(Some(60), "MEGA is busy")),
        Some(code) => return Err(Error::other(mega_code(code))),
        None => {}
    }
    let url = first["g"]
        .as_str()
        .ok_or_else(|| Error::other("MEGA gave no download link"))?
        .to_string();
    let iv = node.aes_iv().copied().unwrap_or_default();
    Ok(Source {
        url,
        size: Some(node.size()),
        mega: Some(MegaKey {
            key: *node.aes_key(),
            iv,
        }),
        api_key: None,
        headers: Vec::new(),
    })
}

/// Host key for MEGA's session in `host_accounts` and [`Http::host_session`].
pub const MEGA: &str = "mega";
const ESID: i64 = -15;
const EMFAREQUIRED: i64 = -26;

/// Sent to the frontend when MEGA wants the account's 2FA code.
pub const NEEDS_2FA: &str = "2FA code needed";

async fn mega_request(http: &Http, body: &Value, query: &str, sid: Option<&str>) -> Result<Value> {
    let sid = sid.map(|s| format!("&sid={s}")).unwrap_or_default();
    let v: Value = http
        .client()
        .post(format!(
            "https://g.api.mega.co.nz/cs?id={}{sid}{query}",
            crate::db::now()
        ))
        .json(body)
        .send()
        .await?
        .json()
        .await?;
    Ok(v.as_array().and_then(|a| a.first()).cloned().unwrap_or(v))
}

/// Logs in to MEGA and returns the session ID. Only the session ID is
/// kept: it's all a download needs to count against the account, and it
/// holds none of the account's keys.
pub async fn mega_login(
    http: &Http,
    email: &str,
    password: &str,
    code: Option<&str>,
) -> Result<String> {
    let mut network = http.network.enter()?;
    network.run(async {
        let mut client = mega_client(http)?;
        let code = code.map(str::trim).filter(|c| !c.is_empty());
        if let Err(e) = client.login(email.trim(), password, code).await {
            return Err(match e {
                mega::Error::MegaError { code: c } => match c as i64 {
                    EMFAREQUIRED => Error::other(NEEDS_2FA),
                    -9 => Error::other("MEGA: wrong email or password"),
                    -16 => Error::other("MEGA: this account is blocked"),
                    -6 | -4 => Error::other("MEGA: too many attempts; wait a while and try again"),
                    -7 | -2 if code.is_some() => Error::other("MEGA: wrong 2FA code"),
                    n => Error::other(format!("MEGA: login failed ({n})")),
                },
                e => mega_err(e),
            });
        }
        let session = client.serialize_session().await.map_err(mega_err)?;
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, session)
            .map_err(|e| Error::other(format!("MEGA session: {e}")))?;
        // [kind][16-byte key][session ID]
        let sid = bytes
            .get(17..)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::other("MEGA gave no session"))?;
        Ok(base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            sid,
        ))
    }).await?
}

/// The account's plan and transfer quota, for the Accounts page.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostQuota {
    pub plan: String,
    /// Bytes of transfer quota used and allowed (paid plans).
    pub used: Option<u64>,
    pub limit: Option<u64>,
    /// Anything else worth showing (e.g. prepaid credit).
    pub note: Option<String>,
}

pub async fn mega_quota(http: &Http, sid: &str) -> Result<HostQuota> {
    let mut network = http.network.enter()?;
    network.run(async {
        let body = serde_json::json!([{"a": "uq", "xfer": 1, "pro": 1}]);
        let v = mega_request(http, &body, "", Some(sid)).await?;
        if let Some(code) = v.as_i64() {
            if code == ESID {
                crate::logins::lost(crate::logins::HOST, MEGA);
            }
            return Err(Error::other(if code == ESID {
                "the MEGA session has ended; log in again".to_string()
            } else {
                mega_code(code)
            }));
        }
        let plan = match v["utype"].as_i64().unwrap_or(0) {
            0 => "Free",
            1 => "Pro I",
            2 => "Pro II",
            3 => "Pro III",
            4 => "Pro Lite",
            _ => "Pro",
        }
        .to_string();
        let limit = v["mxfer"].as_u64().filter(|&n| n > 0);
        let used = limit.and_then(|_| {
            v["caxfer"]
                .as_u64()
                .map(|a| a + v["csxfer"].as_u64().unwrap_or(0))
        });
        Ok(HostQuota {
            plan,
            used,
            limit,
            note: None,
        })
    }).await?
}

/// Ends the session on MEGA's side too (best effort).
pub async fn mega_logout(http: &Http, sid: &str) {
    let Ok(mut network) = http.network.enter() else { return };
    let _ = network.run(async {
        let body = serde_json::json!([{"a": "sml"}]);
        let _ = mega_request(http, &body, "", Some(sid)).await;
    }).await;
}

/// The picture MEGA keeps for a file (the larger preview where there is
/// one, else the small thumbnail), as JPEG bytes. MEGA makes these for
/// images and videos when they're uploaded from its apps.
pub async fn mega_picture(http: &Http, link: &str) -> Result<Option<Vec<u8>>> {
    let mut network = http.network.enter()?;
    network.run(async {
        // File thumbnails can be requested without a post or any passwords.
        // Leave protected files on the normal placeholder until saved locally.
        if mega_is_protected(link) { return Ok(None) }
        guarded(mega_picture_inner(http, link)).await
    }).await?
}

async fn mega_picture_inner(http: &Http, link: &str) -> Result<Option<Vec<u8>>> {
    let client = mega_client(http)?;
    let (root, child) = mega_parts(link);
    let nodes = client.fetch_public_nodes(&root).await.map_err(mega_err)?;
    let node = match &child {
        Some(c) => nodes.get_node_by_handle(c),
        None => nodes.iter().find(|n| n.kind() == mega::NodeKind::File),
    }
    .ok_or_else(|| Error::other("MEGA: the file isn't in that link any more"))?;
    let mut out = futures_util::io::Cursor::new(Vec::new());
    if client.download_preview_image(node, &mut out).await.is_ok() && !out.get_ref().is_empty() {
        return Ok(Some(out.into_inner()));
    }
    let mut out = futures_util::io::Cursor::new(Vec::new());
    match client.download_thumbnail(node, &mut out).await {
        Ok(()) if !out.get_ref().is_empty() => Ok(Some(out.into_inner())),
        Ok(()) | Err(mega::Error::NodeAttributeNotFound) => Ok(None),
        Err(e) => Err(mega_err(e)),
    }
}

/// MEGA says the file is gone for good (removed, taken down, blocked, or
/// the link doesn't exist), as opposed to quota and busy answers that pass.
pub fn mega_gone(e: &Error) -> bool {
    match e {
        Error::NotFound | Error::Api { status: 404 | 410, .. } => true,
        _ => {
            let m = e.to_string();
            m.contains("MEGA: the file was removed") || m.contains("MEGA: the file was taken down or blocked")
        }
    }
}

fn mega_code(code: i64) -> String {
    match code {
        -3 => "MEGA is busy; try again shortly".into(),
        -9 => "MEGA: the file was removed".into(),
        -11 | -16 => "MEGA: the file was taken down or blocked".into(),
        -17 | -18 => {
            "MEGA: download quota used up or the file is temporarily unavailable; try again later"
                .into()
        }
        c => format!("MEGA error {c}"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn gofile_spacing_is_the_setting_plus_up_to_three_seconds() {
        super::set_gofile_spacing(5);
        for _ in 0..50 {
            let ms = super::gofile_spacing().as_millis();
            assert!((5000..=8000).contains(&ms), "{ms}");
        }
        super::set_gofile_spacing(0);
        assert!(super::gofile_spacing().as_millis() >= 1000);
        super::set_gofile_spacing(5);
    }

    #[test]
    fn only_a_removed_mega_file_is_gone() {
        use crate::error::Error;
        assert!(super::mega_gone(&Error::other(super::mega_code(-9))));
        assert!(super::mega_gone(&Error::other(super::mega_code(-11))));
        assert!(super::mega_gone(&Error::NotFound));
        assert!(!super::mega_gone(&Error::other(super::mega_code(-18))));
        assert!(!super::mega_gone(&Error::other(super::mega_code(-3))));
        assert!(!super::mega_gone(&Error::Unreachable("connection reset".into())));
    }

    #[test]
    fn finds_links_glued_to_text() {
        let l = super::find_links(
            "",
            "DLhttps://drive.google.com/file/d/12xu1sSju74p9OTaBLYQFn6hg9nEn4MzU/view?usp=sharing",
        );
        assert_eq!(l.len(), 1, "{l:?}");
        assert!(l[0].contains("12xu1sSju74p9OTaBLYQFn6hg9nEn4MzU"));
    }

    use super::*;

    #[test]
    fn mega_file_links_do_not_pick_up_adjacent_prose() {
        let key = "A".repeat(43);
        let first = format!("https://mega.nz/file/Test0001#{key}");
        let second = format!("https://mega.nz/file/Test0002#{key}");
        let html = format!("<a href='{first}'>{first}</a>Black - <a href='{second}'>{second}</a>Honestly");
        let text = format!("{first}Black - {second}Honestly, some prose");
        assert_eq!(find_links(&html, &text), [first.clone(), second.clone()]);
        assert_eq!(find_links("", &text), [first, second]);
        let folder = "https://mega.nz/folder/Folder01#short/file/Child001";
        assert_eq!(canonical(folder).as_deref(), Some(folder));
    }

    #[test]
    fn redgifs_links_become_watch_links() {
        for u in [
            "https://www.redgifs.com/watch/wideoverduemammoth",
            "https://redgifs.com/watch/WideOverdueMammoth#rel=x",
            "https://www.redgifs.com/ifr/wideoverduemammoth",
            "https://media.redgifs.com/WideOverdueMammoth-mobile.mp4",
            "https://media.redgifs.com/WideOverdueMammoth.mp4",
        ] {
            assert_eq!(
                canonical(u).as_deref(),
                Some("https://www.redgifs.com/watch/wideoverduemammoth"),
                "{u}"
            );
        }
        assert_eq!(canonical("https://www.redgifs.com/users/aphy3d"), None);
        let html = r#"<a href="https://www.redgifs.com/watch/wideoverduemammoth">(White)</a>"#;
        assert_eq!(
            link_labels(html)
                .get("https://www.redgifs.com/watch/wideoverduemammoth")
                .map(String::as_str),
            Some("(White)")
        );
    }

    #[test]
    fn catbox_link_text_is_kept_as_a_label() {
        let html = r#"<p><a href="https://files.catbox.moe/yeawet.mp4">Shion <b>Alt</b> 4K</a>
            <a href="https://files.catbox.moe/abc123.mp4">https://files.catbox.moe/abc123.mp4</a>
            <a href="https://mega.nz/file/XNZgGAYD#key">Alt folder</a></p>"#;
        let l = link_labels(html);
        assert_eq!(
            l.get("https://files.catbox.moe/yeawet.mp4")
                .map(String::as_str),
            Some("Shion Alt 4K")
        );
        assert_eq!(l.len(), 1);
    }

    #[test]
    fn finds_and_canonicalises_links() {
        let html = r#"<p><a href="https://mega.nz/file/XNZgGAYD#YjELHRMpej1uzyPNB7R998_BKYEWr9stlg-wjeuktaA">Mega</a></p>
            <p><a href="https://files.catbox.moe/yeawet.mp4">MP4</a></p>
            <p><a href="https://drive.google.com/file/d/1DaUNEEBkQ317rvHkWvQ7FWaM1lxz86-d/view?usp=sharing">GD</a></p>
            <a href="https://x.com/someone">x</a> https://pixeldrain.com/u/abc123 https://mega.nz/#F!AbCd1234!keykeykey
            <a href="https://www.dropbox.com/scl/fi/xyz/file.zip?rlkey=k&amp;dl=0">db</a>
            <a href="https://docs.google.com/document/d/1abcdefghijk/edit">doc</a>"#;
        let links = find_links(html, "");
        assert_eq!(
            links,
            vec![
                "https://mega.nz/file/XNZgGAYD#YjELHRMpej1uzyPNB7R998_BKYEWr9stlg-wjeuktaA",
                "https://files.catbox.moe/yeawet.mp4",
                "https://drive.google.com/file/d/1DaUNEEBkQ317rvHkWvQ7FWaM1lxz86-d",
                "https://www.dropbox.com/scl/fi/xyz/file.zip?rlkey=k&dl=0",
                "https://pixeldrain.com/u/abc123",
                "https://mega.nz/folder/AbCd1234#keykeykey",
            ]
        );
        assert_eq!(
            dropbox_direct("https://www.dropbox.com/scl/fi/xyz/file.zip?rlkey=k&dl=0"),
            "https://www.dropbox.com/scl/fi/xyz/file.zip?rlkey=k&dl=1"
        );
    }

    #[test]
    fn mega_folder_child_links() {
        let (root, child) = mega_parts("https://mega.nz/folder/ROOT#KEY/file/CHILD");
        assert_eq!(root, "https://mega.nz/folder/ROOT#KEY");
        assert_eq!(child.as_deref(), Some("CHILD"));
        assert_eq!(
            mega_parts("https://mega.nz/file/H#K"),
            ("https://mega.nz/file/H#K".to_string(), None)
        );
    }

    /// Decrypting from any offset gives the same bytes as decrypting from 0
    /// (what resuming a MEGA download relies on).
    #[test]
    fn mega_decrypts_from_any_offset() {
        let key = MegaKey {
            key: *b"0123456789abcdef",
            iv: *b"ivivivi!",
        };
        let plain: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        let mut enc = plain.clone();
        decrypt(&mut key.at(0), &mut enc);
        assert_ne!(enc, plain);
        for off in [0usize, 1, 15, 16, 17, 4095, 4999] {
            let mut tail = enc[off..].to_vec();
            decrypt(&mut key.at(off as u64), &mut tail);
            assert_eq!(tail, plain[off..], "offset {off}");
        }
    }

    #[test]
    fn dedupes_same_file_on_several_hosts() {
        let f = |url: &str, size, host| ExtFile {
            url: url.into(),
            name: "x.mp4".into(),
            size,
            host,
            sha256: None,
            md5: None,
            uploaded: None,
        };
        let out = dedupe(vec![
            f("https://mega.nz/file/a#b", Some(100), Host::Mega),
            f("https://files.catbox.moe/a.mp4", Some(100), Host::Catbox),
            f(
                "https://drive.google.com/file/d/aaaaaaaaaaaa",
                None,
                Host::GoogleDrive,
            ),
            f("https://pixeldrain.com/u/z", Some(7), Host::Pixeldrain),
        ]);
        let urls: Vec<&str> = out.iter().map(|f| f.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://files.catbox.moe/a.mp4",
                "https://pixeldrain.com/u/z",
                "https://drive.google.com/file/d/aaaaaaaaaaaa"
            ]
        );
        // The same SHA-256 is the same file, with or without a size.
        let h = "AB".repeat(32);
        let hashed = dedupe(vec![
            ExtFile {
                sha256: sha256_hex(&Value::String(h.clone())),
                md5: None,
                ..f("https://www.mediafire.com/file/q", None, Host::Mediafire)
            },
            ExtFile {
                sha256: sha256_hex(&Value::String(h.to_lowercase())),
                md5: None,
                ..f("https://pixeldrain.com/u/y", Some(5), Host::Pixeldrain)
            },
        ]);
        assert_eq!(hashed.len(), 1);
        assert_eq!(hashed[0].url, "https://pixeldrain.com/u/y");
        assert_eq!(sha256_hex(&Value::String("abc".into())), None);
        let m = "0123456789abcdef".repeat(2);
        let by_md5 = dedupe(vec![
            ExtFile {
                md5: md5_hex(&Value::String(m.clone())),
                ..f("https://gofile.io/d/a#1", None, Host::Gofile)
            },
            ExtFile {
                md5: md5_hex(&Value::String(m.to_uppercase())),
                ..f("https://gofile.io/d/b#2", None, Host::Gofile)
            },
        ]);
        assert_eq!(by_md5.len(), 1);
        // catbox's made-up name gives way to the name on another host.
        let named = dedupe(vec![
            ExtFile {
                name: "Full Video 4K.mp4".into(),
                ..f("https://mega.nz/file/a#b", Some(100), Host::Mega)
            },
            ExtFile {
                name: "q7w8e9.mp4".into(),
                ..f(
                    "https://files.catbox.moe/q7w8e9.mp4",
                    Some(100),
                    Host::Catbox,
                )
            },
        ]);
        assert_eq!(named.len(), 1);
        assert_eq!(named[0].url, "https://files.catbox.moe/q7w8e9.mp4");
        assert_eq!(named[0].name, "Full Video 4K.mp4");
        // The same size under two different names: two files, both kept.
        let two = dedupe(vec![
            ExtFile { name: "Scene (White).mp4".into(), ..f("https://mega.nz/file/w#1", Some(100), Host::Mega) },
            ExtFile { name: "Scene (Black).mp4".into(), ..f("https://mega.nz/file/k#2", Some(100), Host::Mega) },
            ExtFile { name: "scene_white.MP4".into(), ..f("https://pixeldrain.com/u/w", Some(100), Host::Pixeldrain) },
        ]);
        let urls: Vec<&str> = two.iter().map(|f| f.url.as_str()).collect();
        assert_eq!(urls, vec!["https://pixeldrain.com/u/w", "https://mega.nz/file/k#2"]);
    }

    #[test]
    fn mega_protected_children_keep_the_encrypted_share_url() {
        let parent = "https://mega.nz/#P!AgBBQkNERUYAAQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eH4byjifJKpKsmYI5nm5vzCHU1xfnSrkWMrzFwkzrzm1XqGTjh4qGaCULjdJUnuhl2w";
        let child = mega_file_url(parent, true, "abcdefgh");
        assert_eq!(mega_parts(&child), (parent.into(), Some("abcdefgh".into())));
        assert_eq!(canonical(&child).as_deref(), Some(child.as_str()));
        assert_eq!(
            canonical(&child.replace("mega.nz", "mega.io")).as_deref(),
            Some(child.as_str())
        );
        assert_eq!(find_links("", parent), [parent]);
        assert_eq!(mega_file_url(parent, false, "unused"), parent);
        assert!(canonical("https://mega.nz/#P!invalid").is_none());
        assert!(canonical(&format!("{parent}/file/bad!child")).is_none());
    }

    #[tokio::test]
    async fn mega_protected_passwords_are_checked_before_listing_and_child_resolution() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin =
            url::Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            // Exactly one provider request for the completed list attempt;
            // the wrong password must not trigger a network request.
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            while !req.ends_with(b"\r\n\r\n") {
                req.push(sock.read_u8().await.unwrap());
            }
            let first = String::from_utf8_lossy(&req);
            assert!(first.lines().next().unwrap().contains("n=QUJDREVG"));
            let len = first.lines().find_map(|line| {
                let (key, len) = line.split_once(':')?;
                key.eq_ignore_ascii_case("content-length").then(|| len.trim().parse::<usize>().ok()).flatten()
            }).unwrap_or(0);
            if len > 0 {
                sock.read_exact(&mut vec![0; len]).await.unwrap();
            }
            let body = r#"[{"sn":"example","f":[{"t":0,"a":"S8ooXwq7l4nTm1fc1UAUTjlK8u3AIz6r7omtY_A6360","h":"abcdefgh","p":"QUJDREVG","ts":0,"u":"TEST-OWNER","k":"QUJDREVG:NMM7fxT9U9zqJeAaAuFnJ9choPGUIxgi85hwbdH_8rc","s":12}]}]"#;
            sock.write_all(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            ).as_bytes()).await.unwrap();
        });
        let client = mega::Client::builder()
            .origin(origin)
            .max_retries(1)
            .timeout(Some(std::time::Duration::from_secs(3)))
            .build(reqwest::Client::builder().no_proxy().build().unwrap())
            .unwrap();
        let share = "https://mega.nz/#P!AgBBQkNERUYAAQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eH4byjifJKpKsmYI5nm5vzCHU1xfnSrkWMrzFwkzrzm1XqGTjh4qGaCULjdJUnuhl2w";
        let wrong = mega_nodes(&client, share, &["wrong test password".into()]).await;
        assert!(matches!(wrong, Err(e) if e.to_string().contains("none of the post")));
        let (nodes, folder) = mega_nodes(
            &client,
            share,
            &["wrong test password".into(), "synthetic test".into()],
        )
        .await
        .unwrap();
        assert!(folder);
        let file = nodes.get_node_by_handle("abcdefgh").unwrap();
        assert_eq!(file.name(), "example.txt");
        assert_eq!(file.size(), 12);
        assert_eq!(file.download_id(), Some("QUJDREVG"));
        let child_link = mega_file_url(share, folder, file.handle());
        let (root, child) = mega_parts(&child_link);
        assert_eq!(root, share);
        assert_eq!(child.as_deref(), Some("abcdefgh"));
        server.await.unwrap();
    }

    #[test]
    fn google_pages() {
        let form = r#"<html><form id="download-form" action="https://drive.usercontent.google.com/download" method="get">
            <input type="hidden" name="id" value="1Dau"><input type="hidden" name="export" value="download">
            <input type="hidden" name="confirm" value="t"><input type="hidden" name="uuid" value="ab-12"></form>"#;
        assert_eq!(
            gdrive_form_url(form, "1Dau", Some("0-test_key")).as_deref(),
            Some("https://drive.usercontent.google.com/download?id=1Dau&export=download&confirm=t&uuid=ab-12&resourcekey=0-test_key")
        );
        assert!(gdrive_form_url(form, "different", None).is_none());
        assert!(gdrive_form_url(
            &form.replace("drive.usercontent.google.com", "example.test"),
            "1Dau",
            None
        )
        .is_none());
        let folder = r#"<div class="flip-entry"><a href="https://drive.google.com/file/d/FILEID1234/view?usp=drive_web&amp;resourcekey=0-Hi" target="_blank">
            <div class="flip-entry-info"><div class="flip-entry-title">Part 1.rar</div></div></a></div>
            <div class="flip-entry"><a href="/drive/folders/SUBFOLDER12" target="_blank">
            <div class="flip-entry-title">Extras</div></a></div>"#;
        let entries = gdrive_folder_entries(folder);
        assert_eq!(
            entries[0],
            (
                false,
                "https://drive.google.com/file/d/FILEID1234?resourcekey=0-Hi".to_string(),
                "Part 1.rar".to_string()
            )
        );
        assert_eq!(
            entries[1],
            (
                true,
                "https://drive.google.com/drive/folders/SUBFOLDER12".to_string(),
                "Extras".to_string()
            )
        );
        assert_eq!(
            disposition_name(
                r#"attachment; filename="a b.zip"; filename*=UTF-8''a%20b%20%C3%A9.zip"#
            )
            .as_deref(),
            Some("a b é.zip")
        );
    }

    #[test]
    fn gofile_links() {
        assert_eq!(detect("https://gofile.io/d/AbC123"), Some(Host::Gofile));
        assert_eq!(
            canonical("https://www.gofile.io/d/AbC123?x=1").as_deref(),
            Some("https://gofile.io/d/AbC123")
        );
        assert_eq!(
            canonical("https://gofile.io/d/AbC123#9f1c-22aa").as_deref(),
            Some("https://gofile.io/d/AbC123#9f1c-22aa")
        );
        assert_eq!(canonical("https://gofile.io/premium"), None);
        let html = r#"<a href="https://gofile.io/d/Xy9">mirror</a>"#;
        assert_eq!(find_links(html, ""), vec!["https://gofile.io/d/Xy9"]);
    }

    #[test]
    fn gofile_password_challenges_retry_only_password_errors() {
        use serde_json::json;

        for status in ["error-passwordRequired", "error-passwordWrong"] {
            assert!(gofile_needs_password(&gofile_err(status)));
        }
        for status in [
            "error-notPremium",
            "error-token",
            "error-wrongToken",
            "error-notFound",
            "error-rateLimit",
            "error-accountId",
            "error-forbidden",
        ] {
            assert!(!gofile_needs_password(&gofile_err(status)));
        }
        for data in [
            json!({"passwordStatus": "passwordRequired"}),
            json!({"password": true, "canAccess": false, "passwordStatus": "passwordWrong"}),
            json!({"password": true, "canAccess": false}),
        ] {
            assert!(gofile_needs_password(&gofile_data_access_error(&data).unwrap()));
        }
        for data in [
            json!({"canAccess": false, "expire": 1234}),
            json!({"canAccess": false, "public": false}),
        ] {
            assert!(!gofile_needs_password(&gofile_data_access_error(&data).unwrap()));
        }
        assert!(gofile_data_access_error(&json!({"canAccess": true, "password": true})).is_none());
    }

    #[test]
    fn gofile_only_sends_credentials_to_its_https_download_hosts() {
        assert!(
            gofile_download_link("https://store-1.gofile.io/download/web/file/a.zip").is_some()
        );
        for url in [
            "https://store-1.gofile.io.evil.test/download/web/file/a.zip",
            "https://store-1.gofile.io:9443/download/web/file/a.zip",
            "https://store-1.gofile.io@evil.test/download/web/file/a.zip",
            "http://store-1.gofile.io/download/web/file/a.zip",
            "https://store-1.gofile.io/other",
        ] {
            assert_eq!(gofile_download_link(url), None, "{url}");
        }
        assert_ne!(
            gofile_seen_key("abc", "file"),
            gofile_seen_key("def", "file")
        );
        assert_eq!(
            gofile_password_hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[tokio::test]
    async fn gofile_walk_handles_large_nested_lists_without_duplicates_or_cycles() {
        use serde_json::json;
        let files =
            gofile_walk("ROOT", |folder, _listed| async move {
                let mut entries: Vec<_> = (0..120).map(|i| json!({
                "id": format!("{folder}-{i}"), "type": "file", "name": "test.txt", "size": 2
            })).collect();
                entries.push(entries[0].clone());
                entries.push(json!({"id": "ROOT", "type": "folder"}));
                if folder == "ROOT" {
                    entries.extend((1..12).map(|i| {
                        json!({
                            "id": format!("child-{i}"), "type": "folder"
                        })
                    }));
                }
                Ok((json!({"type": "folder"}), entries))
            })
            .await
            .unwrap();
        assert_eq!(files.len(), 1000);
        assert_eq!(
            files
                .iter()
                .map(|f| &f.url)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            1000
        );
        assert_eq!(
            gofile_parts(&files[0].url),
            Some(("ROOT".into(), Some("ROOT-0".into())))
        );
        assert_eq!(files[0].size, Some(2));
    }

    #[tokio::test]
    async fn gofile_walk_reuses_complete_inlined_children_and_fetches_partial_ones() {
        use serde_json::json;
        let result = gofile_walk("ROOT", |folder, _listed| async move {
            let entries = match folder.as_str() {
                "ROOT" => vec![
                    json!({"id": "embedded", "type": "folder", "childrenCount": 1, "children": {
                        "first": {"id": "first", "type": "file", "name": "first.txt"}
                    }}),
                    json!({"id": "partial", "type": "folder", "childrenCount": 2, "children": {}}),
                ],
                "partial" => vec![json!({"id": "second", "type": "file", "name": "second.txt"})],
                _ => panic!("complete inlined folder fetched again"),
            };
            Ok((json!({"type": "folder"}), entries))
        })
        .await
        .unwrap();
        assert_eq!(
            result.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            ["second.txt", "first.txt"]
        );
    }

    #[tokio::test]
    async fn gofile_walk_propagates_provider_cooldown_without_retrying() {
        let calls = std::cell::Cell::new(0);
        let result = gofile_walk("ROOT", |_, _listed| {
            calls.set(calls.get() + 1);
            async { Err(Error::source_limit(Some(1200), "test limit")) }
        })
        .await;
        assert_eq!(calls.get(), 1);
        assert!(matches!(
            result,
            Err(Error::SourceLimit {
                wait: Some(1200),
                ..
            })
        ));
    }

    #[test]
    fn source_places_ranges_without_losing_headers() {
        let dir = tempfile::tempdir().unwrap();
        let http = Http::new(crate::db::Db::open(&dir.path().join("test.db")).unwrap()).unwrap();
        let url = "https://example.test/file";
        let plain = Source {
            api_key: Some("fixture".into()),
            headers: vec![("Referer", "https://example.test/".into())],
            ..Source::plain(url.into())
        };
        let request = plain.request(&http, 3).build().unwrap();
        assert_eq!(request.url().as_str(), url);
        assert_eq!(request.headers()[RANGE], "bytes=3-");
        assert_eq!(request.headers()["referer"], "https://example.test/");
        assert_eq!(request.headers()["authorization"], "Basic OmZpeHR1cmU=");
        assert!(!plain.request(&http, 0).build().unwrap().headers().contains_key(RANGE));

        let mega = Source {
            size: Some(10),
            mega: Some(MegaKey { key: [0; 16], iv: [0; 8] }),
            ..Source::plain(url.into())
        };
        for (start, target) in [(0, "/file/0-9"), (3, "/file/3-9")] {
            let request = mega.request(&http, start).build().unwrap();
            assert_eq!(request.url().path(), target);
            assert!(!request.headers().contains_key(RANGE));
        }
    }

    #[tokio::test]
    async fn gofile_listing_supplies_a_resumable_download_request_without_another_lookup() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("stashddl-gofile-source-{}.db", std::process::id()));
        let http = Http::new(crate::db::Db::open(&path).unwrap()).unwrap();
        let token = "local-fixture-token";
        http.set_host_session(GOFILE, Some(token.to_string()));
        let data = serde_json::json!({
            "id": "test-file", "type": "file", "name": "sample.txt", "size": 10,
            "link": "https://store-1.gofile.io/download/web/test-file/sample.txt",
        });
        gofile_remember(token, std::slice::from_ref(&data));
        let file = gofile_file("TEST", &data).unwrap();
        let source = source(&http, &file.url).await.unwrap();
        assert_eq!(source.size, Some(10));
        let request = source.request(&http, 3).build().unwrap();
        assert_eq!(request.url().host_str(), Some("store-1.gofile.io"));
        assert_eq!(request.headers()[RANGE], "bytes=3-");
        assert_eq!(request.headers()["cookie"], "accountToken=local-fixture-token");
        drop(http);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn gofile_listing() {
        let data: Value = serde_json::from_str(
            r#"{"type":"folder","id":"uuid-1","code":"AbC123","children":{
                "f2":{"id":"f2","type":"file","name":"b.zip","size":20,"link":"https://store1.gofile.io/download/web/f2/b.zip"},
                "d1":{"id":"d1","type":"folder","name":"Extras"},
                "f1":{"id":"f1","type":"file","name":"a.mp4","size":10,"createTime":1700000000}}}"#,
        )
        .unwrap();
        let kids = gofile_kids(&data);
        let names: Vec<_> = kids.iter().map(|k| k["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Extras", "a.mp4", "b.zip"]);
        let f = gofile_file("AbC123", &kids[1]).unwrap();
        assert_eq!(f.url, "https://gofile.io/d/AbC123#f1");
        assert_eq!((f.name.as_str(), f.size), ("a.mp4", Some(10)));
        assert_eq!(f.uploaded, Some(1_700_000_000));
        assert_eq!(
            gofile_parts(&f.url),
            Some(("AbC123".to_string(), Some("f1".to_string())))
        );
    }

    #[test]
    fn host_dates() {
        use super::date_value;
        let t = Some(1_700_000_000);
        assert_eq!(date_value(&serde_json::json!(1_700_000_000)), t);
        assert_eq!(date_value(&serde_json::json!(1_700_000_000_123i64)), t);
        assert_eq!(date_value(&serde_json::json!("1700000000")), t);
        assert_eq!(date_value(&serde_json::json!("2023-11-14T22:13:20.000Z")), t);
        assert_eq!(date_value(&serde_json::json!("2023-11-14 22:13:20")), t);
        assert_eq!(date_value(&serde_json::json!("soon")), None);
        assert_eq!(date_value(&serde_json::json!(0)), None);
        assert_eq!(date_value(&Value::Null), None);
    }

    #[test]
    fn mega_keys_given_apart_from_the_link() {
        let fk = "iTyzjIuiSa-ae-Wkp_n7CQ";
        let html = format!(
            r#"<p>Folder: <a href="https://mega.nz/folder/i7IEFRwL">https://mega.nz/folder/i7IEFRwL</a></p><p>Key: {fk}</p>"#
        );
        assert_eq!(
            find_links(&html, ""),
            vec![format!("https://mega.nz/folder/i7IEFRwL#{fk}")]
        );
        // Legacy form, key with a "#" in front, in the plain text.
        let file_key = "Ab3dEfGhIjKlMnOpQrStUvWxYz0123456789_-abcdE";
        assert_eq!(file_key.len(), 43);
        assert_eq!(
            find_links(
                "",
                &format!("https://mega.nz/#!AbCd1234\ndecryption key: #{file_key}")
            ),
            vec![format!("https://mega.nz/file/AbCd1234#{file_key}")]
        );
        // Two folders, two keys: in order.
        let k2 = "ZZyyXXwwVVuuTTssRRqq12";
        assert_eq!(
            find_links(
                "",
                &format!("Part 1 mega.nz https://mega.nz/folder/aaaaaaaa key {fk}\nPart 2 https://mega.nz/folder/bbbbbbbb key {k2}")
            ),
            vec![
                format!("https://mega.nz/folder/aaaaaaaa#{fk}"),
                format!("https://mega.nz/folder/bbbbbbbb#{k2}")
            ]
        );
        // Two folders, one key: no guessing.
        assert!(find_links(
            "",
            &format!("https://mega.nz/folder/aaaaaaaa https://mega.nz/folder/bbbbbbbb key {fk}")
        )
        .is_empty());
        // A plain word of that length, or a key inside another link, isn't a key.
        assert!(find_links(
            "",
            "https://mega.nz/folder/aaaaaaaa thisisjustaverylongwor https://example.com/iTyzjIuiSa-ae-Wkp_n7CQ"
        )
        .is_empty());
        // A handle that's also linked with its key stays as that link.
        assert_eq!(
            find_links(
                "",
                &format!("https://mega.nz/folder/i7IEFRwL#{fk} https://mega.nz/folder/i7IEFRwL")
            ),
            vec![format!("https://mega.nz/folder/i7IEFRwL#{fk}")]
        );
    }
}
