//! Where files are downloaded from ("sources"): each site's own file servers
//! and each supported external host. Sources can be switched off in the
//! settings, and are put on hold for a while when they say to slow down or
//! that a download quota is used up (MEGA's transfer quota, HTTP 429/509).
//! A full download drive holds the whole queue until space is free again.
//!
//! Also logs the hosts of external links in posts that aren't supported, so
//! they can be reported as requests.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use parking_lot::Mutex;
use r2d2_sqlite::rusqlite::params;
use regex::Regex;
use serde::Serialize;

use crate::db::now;
use crate::error::{Error, Result};
use crate::external::Host;
use crate::sites::SiteId;

/// The source a file downloads from: the external host's key, or the site
/// whose servers have the file.
pub fn source_of(url: &str, site: &str) -> String {
    match crate::external::detect(url) {
        Some(h) => h.key().to_string(),
        None => match crate::boorus::Booru::for_url(url) {
            Some(b) => b.source_key(),
            None => site.to_string(),
        },
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    pub key: String,
    pub label: String,
    /// An external file host (else the site's own file servers).
    pub external: bool,
}

/// Every source, sites first.
pub fn all() -> Vec<SourceInfo> {
    let sites = SiteId::ALL.iter().map(|s| SourceInfo {
        key: s.as_str().into(),
        label: s.label().into(),
        external: false,
    });
    let hosts = Host::ALL.iter().map(|h| SourceInfo {
        key: h.key().into(),
        label: h.label().into(),
        external: true,
    });
    let boorus = crate::boorus::Booru::all().iter().map(|b| SourceInfo {
        key: b.source_key(),
        label: b.label().into(),
        external: true,
    });
    sites.chain(hosts).chain(boorus).collect()
}

pub fn label(key: &str) -> String {
    all()
        .into_iter()
        .find(|s| s.key == key)
        .map(|s| s.label)
        .unwrap_or_else(|| key.to_string())
}

/// Shown for files whose source is switched off.
pub const SOURCE_OFF: &str = "download source switched off";

// ---- holds -----------------------------------------------------------------

/// A source that may not start files until `until` (unix seconds).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hold {
    pub source: String,
    pub label: String,
    pub reason: String,
    pub since: i64,
    pub until: i64,
}

/// The whole queue waits for free space on the download drive.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskHold {
    pub path: String,
    /// Bytes that should be free before downloads start again.
    pub need: u64,
    pub free: Option<u64>,
    pub since: i64,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HoldState {
    pub sources: Vec<Hold>,
    pub disk: Option<DiskHold>,
}

#[derive(Default)]
pub struct Holds {
    sources: Mutex<HashMap<String, Hold>>,
    /// Holds in a row per source without a finished file between them; the
    /// wait grows with each when the source didn't say how long.
    strikes: Mutex<HashMap<String, u32>>,
    disk: Mutex<Option<(PathBuf, DiskHold)>>,
}

/// Leave at least this much free before starting again after the drive
/// filled up.
const DISK_MARGIN: u64 = 512 * 1024 * 1024;

impl Holds {
    /// Put a source on hold. `wait` is what the host asked for, when it said;
    /// otherwise the wait grows with each hold in a row (5, 15, 30, 60 min).
    /// Returns the hold's end.
    pub fn hold(&self, source: &str, wait: Option<u64>, reason: &str) -> i64 {
        let strikes = {
            let mut s = self.strikes.lock();
            let n = s.entry(source.to_string()).or_insert(0);
            *n += 1;
            *n
        };
        let secs = wait.unwrap_or(match strikes {
            1 => 5 * 60,
            2 => 15 * 60,
            3 => 30 * 60,
            _ => 60 * 60,
        });
        // A few seconds either way are noise; never hold for more than a day.
        let secs = secs.clamp(10, 24 * 3600) as i64;
        let now = now();
        let mut map = self.sources.lock();
        let h = map.entry(source.to_string()).or_insert_with(|| Hold {
            source: source.to_string(),
            label: label(source),
            reason: String::new(),
            since: now,
            until: 0,
        });
        h.reason = reason.to_string();
        h.until = h.until.max(now + secs);
        log::warn!("{}: holding downloads for {secs}s ({reason})", h.label);
        h.until
    }

    /// A file from the source finished: its next hold starts short again.
    pub fn succeeded(&self, source: &str) {
        self.strikes.lock().remove(source);
    }

    pub fn release(&self, source: &str) -> bool {
        self.sources.lock().remove(source).is_some()
    }

    /// Sources on hold right now; expired holds are dropped.
    pub fn held(&self) -> Vec<String> {
        let now = now();
        let mut map = self.sources.lock();
        map.retain(|_, h| h.until > now);
        map.keys().cloned().collect()
    }

    /// The earliest end of a hold, for the supervisor's wake-up.
    pub fn next_end(&self) -> Option<i64> {
        self.sources.lock().values().map(|h| h.until).min()
    }

    pub fn hold_disk(&self, root: &Path, need: u64) {
        let free = free_space(root);
        let mut d = self.disk.lock();
        let since = d.as_ref().map(|(_, h)| h.since).unwrap_or_else(now);
        let need = need.max(d.as_ref().map(|(_, h)| h.need).unwrap_or(0));
        log::warn!(
            "download drive full ({}); holding downloads",
            root.display()
        );
        *d = Some((
            root.to_path_buf(),
            DiskHold {
                path: root.to_string_lossy().into_owned(),
                need,
                free,
                since,
            },
        ));
    }

    /// True while the queue waits for disk space. Checks the drive again, and
    /// lifts the hold once enough is free.
    pub fn disk_full(&self) -> bool {
        let mut d = self.disk.lock();
        let Some((root, h)) = d.as_mut() else {
            return false;
        };
        h.free = free_space(root);
        if h.free.is_some_and(|f| f >= h.need) {
            log::info!("download drive has space again; resuming downloads");
            *d = None;
            return false;
        }
        true
    }

    pub fn release_disk(&self) -> bool {
        self.disk.lock().take().is_some()
    }

    pub fn state(&self) -> HoldState {
        let _ = self.held();
        let mut sources: Vec<Hold> = self.sources.lock().values().cloned().collect();
        sources.sort_by_key(|h| h.until);
        HoldState {
            sources,
            disk: self.disk.lock().as_ref().map(|(_, h)| h.clone()),
        }
    }
}

/// Free bytes on the drive holding `path` (or its nearest existing parent).
pub fn free_space(path: &Path) -> Option<u64> {
    let mut p = path;
    loop {
        if p.exists() {
            return fs4::statvfs(p).ok().map(|s| s.available_space());
        }
        p = p.parent()?;
    }
}

/// Bytes to have free before the queue starts again: the rest of the file
/// that didn't fit, and a margin.
pub fn space_needed(remaining: u64) -> u64 {
    remaining + DISK_MARGIN
}

/// The drive (or the user's quota on it) is full.
pub fn is_disk_full(e: &Error) -> bool {
    let Error::Io(io) = e else {
        return false;
    };
    if io.kind() == std::io::ErrorKind::StorageFull
        || io.kind() == std::io::ErrorKind::QuotaExceeded
    {
        return true;
    }
    // ENOSPC/EDQUOT on Unix; ERROR_HANDLE_DISK_FULL/ERROR_DISK_FULL on Windows.
    let full: &[i32] = if cfg!(windows) {
        &[39, 112]
    } else {
        &[28, 122]
    };
    io.raw_os_error().is_some_and(|c| full.contains(&c))
}

/// Seconds a `Retry-After` header asks for (seconds or an HTTP date).
pub fn retry_after(h: &reqwest::header::HeaderMap) -> Option<u64> {
    let v = h.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(n) = v.parse::<u64>() {
        return Some(n);
    }
    let t = chrono::DateTime::parse_from_rfc2822(v).ok()?.timestamp();
    Some((t - now()).max(0) as u64)
}

// ---- hosts that aren't supported --------------------------------------------

/// Hosts never logged: social sites, creator platforms and other links that
/// don't hold downloads. Users can change the list in the settings.
pub const DEFAULT_IGNORED_HOSTS: &[&str] = &[
    "patreon.com",
    "fanbox.cc",
    "pixiv.net",
    "onlyfans.com",
    "fansly.com",
    "subscribestar.adult",
    "subscribestar.com",
    "gumroad.com",
    "ko-fi.com",
    "boosty.to",
    "fantia.jp",
    "afdian.com",
    "candfans.jp",
    "twitter.com",
    "x.com",
    "t.co",
    "bsky.app",
    "instagram.com",
    "facebook.com",
    "tiktok.com",
    "youtube.com",
    "youtu.be",
    "twitch.tv",
    "reddit.com",
    "discord.gg",
    "discord.com",
    "t.me",
    "tumblr.com",
    "deviantart.com",
    "artstation.com",
    "linktr.ee",
    "carrd.co",
    "google.com",
    "steampowered.com",
    "itch.io",
];

/// Example posts kept per host (post ids only, so this stays small).
const MAX_EXAMPLES: i64 = 200;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsupportedHost {
    pub host: String,
    /// Posts seen linking to it (up to the number kept).
    pub posts: i64,
    pub first_seen: i64,
    pub last_seen: i64,
    pub examples: Vec<HostExample>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostExample {
    pub site: String,
    pub service: String,
    pub creator_id: String,
    pub post_id: String,
    /// The link as the post had it.
    pub link: String,
    pub seen_at: i64,
}

static HREF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)href\s*=\s*["'](https?://[^"']+)["']"#).unwrap());
static BARE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)https?://[^\s<>"'\])]+"#).unwrap());

/// `https://www.Example.com:8080/x` -> `example.com`.
pub fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let host = rest
        .split(['/', '?', '#'])
        .next()?
        .rsplit('@')
        .next()?
        .split(':')
        .next()?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    // A real host name: has a dot, no spaces or odd characters, not an IP.
    let ok = host.contains('.')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && !host.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    ok.then_some(host)
}

/// `host` is `entry` or one of its subdomains.
fn under(host: &str, entry: &str) -> bool {
    let entry = entry.trim().trim_start_matches("www.").to_ascii_lowercase();
    !entry.is_empty() && (host == entry || host.ends_with(&format!(".{entry}")))
}

/// Links in a post whose host isn't supported, isn't one of the sites and
/// isn't ignored: (host, link), one per host.
pub fn unsupported_links(
    html: &str,
    text: &str,
    embed: Option<&str>,
    is_site: impl Fn(&str) -> bool,
    ignored: &[String],
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let found = HREF
        .captures_iter(html)
        .map(|c| c[1].to_string())
        .chain(BARE.find_iter(html).map(|m| m.as_str().to_string()))
        .chain(BARE.find_iter(text).map(|m| m.as_str().to_string()))
        .chain(embed.map(str::to_string));
    for link in found {
        let link = link
            .replace("&amp;", "&")
            .trim_end_matches(['.', ',', ';', '!'])
            .to_string();
        let Some(host) = host_of(&link) else {
            continue;
        };
        if out.iter().any(|(h, _)| *h == host)
            || crate::external::detect(&link).is_some()
            || is_site(&link)
            || ignored.iter().any(|i| under(&host, i))
        {
            continue;
        }
        out.push((host, link));
    }
    out
}

impl crate::core::Core {
    /// Note the unsupported link hosts in a post.
    pub fn log_unsupported_links(&self, p: &crate::sites::Post) {
        let ignored = self.settings().ignored_link_hosts;
        let found = unsupported_links(
            p.html.as_deref().unwrap_or(""),
            &p.text,
            p.embed.as_ref().map(|e| e.url.as_str()),
            |u| self.http.is_known_host(u) || SiteId::ALL.iter().any(|s| site_domain(*s, u)),
            &ignored,
        );
        if found.is_empty() {
            return;
        }
        let Ok(conn) = self.db.conn() else { return };
        let now = now();
        for (host, link) in found {
            let r = conn.execute(
                "INSERT INTO link_hosts (host, first_seen, last_seen) VALUES (?1, ?2, ?2)
                 ON CONFLICT(host) DO UPDATE SET last_seen = excluded.last_seen",
                params![host, now],
            );
            if r.is_err() {
                continue;
            }
            let _ = conn.execute(
                "INSERT OR IGNORE INTO link_host_posts (host, site, service, creator_id, post_id, link, seen_at)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7
                 WHERE (SELECT COUNT(*) FROM link_host_posts WHERE host = ?1) < ?8",
                params![
                    host,
                    p.site.as_str(),
                    p.service,
                    p.creator_id,
                    p.id,
                    link,
                    now,
                    MAX_EXAMPLES
                ],
            );
        }
    }

    /// Logged hosts, most-linked first; ignored ones left out.
    pub fn unsupported_hosts(&self, examples: usize) -> Result<Vec<UnsupportedHost>> {
        let ignored = self.settings().ignored_link_hosts;
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(
            "SELECT h.host, h.first_seen, h.last_seen,
                    (SELECT COUNT(*) FROM link_host_posts p WHERE p.host = h.host) AS n
             FROM link_hosts h ORDER BY n DESC, h.last_seen DESC",
        )?;
        let hosts: Vec<(String, i64, i64, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let mut ex = conn.prepare(
            "SELECT site, service, creator_id, post_id, link, seen_at FROM link_host_posts
             WHERE host = ?1 ORDER BY seen_at DESC LIMIT ?2",
        )?;
        let mut out = Vec::new();
        for (host, first_seen, last_seen, posts) in hosts {
            if ignored.iter().any(|i| under(&host, i)) {
                continue;
            }
            let examples = ex
                .query_map(params![host, examples as i64], |r| {
                    Ok(HostExample {
                        site: r.get(0)?,
                        service: r.get(1)?,
                        creator_id: r.get(2)?,
                        post_id: r.get(3)?,
                        link: r.get(4)?,
                        seen_at: r.get(5)?,
                    })
                })?
                .collect::<std::result::Result<Vec<HostExample>, _>>()?;
            // Logged before the app learned the host: no longer unsupported.
            if !examples.is_empty() && examples.iter().all(|e| crate::external::detect(&e.link).is_some()) {
                continue;
            }
            out.push(UnsupportedHost {
                host,
                posts,
                first_seen,
                last_seen,
                examples,
            });
        }
        Ok(out)
    }

    /// Forget a logged host (it's logged again when seen again).
    pub fn forget_link_host(&self, host: &str) -> Result<()> {
        let conn = self.db.conn()?;
        conn.execute("DELETE FROM link_host_posts WHERE host = ?1", [host])?;
        conn.execute("DELETE FROM link_hosts WHERE host = ?1", [host])?;
        Ok(())
    }

    /// The log as JSON to report hosts for support: each host with its post
    /// count and example posts as links to the sites.
    pub fn export_unsupported_hosts(&self) -> Result<String> {
        let hosts = self.unsupported_hosts(MAX_EXAMPLES as usize)?;
        let list: Vec<serde_json::Value> = hosts
            .iter()
            .map(|h| {
                serde_json::json!({
                    "host": h.host,
                    "url": format!("https://{}", h.host),
                    "postsSeen": h.posts,
                    "firstSeen": chrono::DateTime::from_timestamp(h.first_seen, 0).map(|d| d.to_rfc3339()),
                    "lastSeen": chrono::DateTime::from_timestamp(h.last_seen, 0).map(|d| d.to_rfc3339()),
                    "examples": h.examples.iter().map(|e| serde_json::json!({
                        "link": e.link,
                        "post": SiteId::parse(&e.site)
                            .map(|id| self.post_url(id, &e.service, &e.creator_id, &e.post_id))
                            .unwrap_or_default(),
                        "site": e.site,
                        "service": e.service,
                        "creatorId": e.creator_id,
                        "postId": e.post_id,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        Ok(serde_json::to_string_pretty(&serde_json::json!({
            "about": "External link hosts seen in posts that The Argonaut can't download from yet. \
                      Each has the number of posts seen linking to it and example links with their posts.",
            "app": format!("The Argonaut {}", env!("CARGO_PKG_VERSION")),
            "exportedAt": chrono::Utc::now().to_rfc3339(),
            "hosts": list,
        }))?)
    }
}

/// The site's usual domains, whichever one the settings point at.
fn site_domain(site: SiteId, url: &str) -> bool {
    let Some(host) = host_of(url) else {
        return false;
    };
    let names: &[&str] = match site {
        SiteId::Kemono => &["kemono.su", "kemono.cr", "kemono.party"],
        SiteId::Coomer => &["coomer.su", "coomer.st", "coomer.party"],
        SiteId::Cumst => &["cum.st"],
        SiteId::Pawchive => &["pawchive.pw"],
    };
    names.iter().any(|n| under(&host, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_normalised() {
        assert_eq!(
            host_of("https://www.Gofile.io/d/abc").as_deref(),
            Some("gofile.io")
        );
        assert_eq!(
            host_of("http://user@files.example.com:8080/x").as_deref(),
            Some("files.example.com")
        );
        assert_eq!(host_of("https://192.168.1.1/x"), None);
        assert_eq!(host_of("https://localhost/x"), None);
    }

    #[test]
    fn only_unsupported_hosts_are_logged() {
        let html = r#"<a href="https://mega.nz/file/abc#key">mega</a>
            <a href="https://gofile.io/d/xyz">gofile</a> https://www.sendgb.com/AbCdEf
            <a href="https://www.patreon.com/posts/1">patreon</a>
            <a href="https://kemono.cr/patreon/user/1">self</a>
            https://cdn.patreon.com/x.png https://www.terabox.com/s/1q2w3e."#;
        let ignored: Vec<String> = DEFAULT_IGNORED_HOSTS
            .iter()
            .map(|s| s.to_string())
            .collect();
        let found = unsupported_links(html, "", None, |u| site_domain(SiteId::Kemono, u), &ignored);
        let hosts: Vec<&str> = found.iter().map(|(h, _)| h.as_str()).collect();
        // Supported hosts (MEGA, Gofile, ...) aren't logged.
        assert_eq!(hosts, ["sendgb.com", "terabox.com"]);
        assert_eq!(found[1].1, "https://www.terabox.com/s/1q2w3e");
    }

    #[test]
    fn holds_grow_until_a_file_finishes() {
        let h = Holds::default();
        let t = now();
        let a = h.hold("mega", None, "quota");
        assert!((a - t - 300).abs() <= 2);
        h.release("mega");
        let b = h.hold("mega", None, "quota");
        assert!((b - t - 900).abs() <= 2);
        assert_eq!(h.held(), ["mega"]);
        h.release("mega");
        h.succeeded("mega");
        let c = h.hold("mega", Some(42), "told to wait");
        assert!((c - t - 42).abs() <= 2);
    }

    #[test]
    fn full_disk_errors_are_recognised() {
        let e = Error::Io(std::io::Error::from_raw_os_error(if cfg!(windows) {
            112
        } else {
            28
        }));
        assert!(is_disk_full(&e));
        assert!(!is_disk_full(&Error::other("x")));
    }
}
