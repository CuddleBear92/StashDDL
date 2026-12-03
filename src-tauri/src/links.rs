//! Turn links in post text that point at a source platform post (Patreon,
//! Fanbox, OnlyFans, …) or at one of our sites into an in-app post, and
//! remember the answers.

use serde::{Deserialize, Serialize};

use crate::sites::SiteId;

/// A post a link was resolved to.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LinkTarget {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub post_id: String,
}

/// What a URL refers to, before resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceRef {
    /// A post on a source platform (service + that platform's post id).
    Platform { service: String, post_id: String },
    /// A post page on one of our sites (or an old domain of one).
    Ours(LinkTarget),
}

fn split_url(url: &str) -> Option<(String, Vec<String>)> {
    let rest = url.trim().split_once("://")?.1;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.split(':').next()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    let path = path.split(['?', '#']).next().unwrap_or("");
    let segs = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    Some((host, segs))
}

fn trailing_digits(seg: &str) -> Option<String> {
    let d: String = seg
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    (!d.is_empty()).then_some(d)
}

/// Known old/alternate domains of our sites, besides the configured ones.
fn our_site_for_host(host: &str, configured: &dyn Fn(SiteId) -> String) -> Option<SiteId> {
    for site in SiteId::ALL {
        if host == configured(site) {
            return Some(site);
        }
    }
    match host {
        "kemono.su" | "kemono.party" | "kemono.cr" => Some(SiteId::Kemono),
        "coomer.su" | "coomer.party" | "coomer.st" => Some(SiteId::Coomer),
        "pawchive.st" | "pawchive.pw" => Some(SiteId::Pawchive),
        "cum.st" => Some(SiteId::Cumst),
        _ => None,
    }
}

/// Recognise post links. `configured` gives each site's current host.
pub fn parse(url: &str, configured: &dyn Fn(SiteId) -> String) -> Option<SourceRef> {
    let (host, segs) = split_url(url)?;
    let seg = |i: usize| segs.get(i).map(String::as_str).unwrap_or("");

    // Our own sites: /{service}/user/{creator}/post/{id}, cum.st /creators/{service}/{creator}/dm/{uuid}
    if let Some(site) = our_site_for_host(&host, configured) {
        if seg(1) == "user" && seg(3) == "post" && !seg(4).is_empty() {
            return Some(SourceRef::Ours(LinkTarget {
                site,
                service: seg(0).into(),
                creator_id: seg(2).into(),
                post_id: seg(4).into(),
            }));
        }
        if seg(0) == "creators" && seg(3) == "dm" && !seg(4).is_empty() {
            return Some(SourceRef::Ours(LinkTarget {
                site,
                service: seg(1).into(),
                creator_id: seg(2).into(),
                post_id: format!("{}{}", crate::sites::DM_PREFIX, seg(4)),
            }));
        }
        return None;
    }

    let platform = |service: &str, id: String| {
        Some(SourceRef::Platform {
            service: service.into(),
            post_id: id,
        })
    };
    match host.as_str() {
        // patreon.com/posts/<slug>-<id>, patreon.com/<creator>/posts/<slug>-<id>
        "patreon.com" => {
            let i = segs.iter().position(|s| s == "posts")?;
            platform("patreon", trailing_digits(segs.get(i + 1)?)?)
        }
        // <creator>.fanbox.cc/posts/<id>, fanbox.cc/@creator/posts/<id>
        h if h == "fanbox.cc" || h.ends_with(".fanbox.cc") => {
            let i = segs.iter().position(|s| s == "posts")?;
            platform("fanbox", trailing_digits(segs.get(i + 1)?)?)
        }
        "fantia.jp" if seg(0) == "posts" => platform("fantia", trailing_digits(seg(1))?),
        // onlyfans.com/<postId>/<username>
        "onlyfans.com" if seg(0).chars().all(|c| c.is_ascii_digit()) && !seg(0).is_empty() => {
            platform("onlyfans", seg(0).into())
        }
        "fansly.com" if seg(0) == "post" => platform("fansly", trailing_digits(seg(1))?),
        "subscribestar.com" | "subscribestar.adult" if seg(0) == "posts" => {
            platform("subscribestar", trailing_digits(seg(1))?)
        }
        "boosty.to" if seg(1) == "posts" && !seg(2).is_empty() => platform("boosty", seg(2).into()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts(s: SiteId) -> String {
        s.default_base().split("://").nth(1).unwrap().to_string()
    }

    fn p(url: &str) -> Option<SourceRef> {
        parse(url, &hosts)
    }

    fn platform(service: &str, id: &str) -> Option<SourceRef> {
        Some(SourceRef::Platform {
            service: service.into(),
            post_id: id.into(),
        })
    }

    #[test]
    fn recognises_source_links() {
        assert_eq!(
            p("https://www.patreon.com/dmitrys/posts/charlie-mirror-173428608"),
            platform("patreon", "173428608")
        );
        assert_eq!(
            p("https://www.patreon.com/posts/some-title-12345?utm_source=x"),
            platform("patreon", "12345")
        );
        assert_eq!(
            p("https://patreon.com/posts/12345"),
            platform("patreon", "12345")
        );
        assert_eq!(
            p("https://artist.fanbox.cc/posts/7654321"),
            platform("fanbox", "7654321")
        );
        assert_eq!(
            p("https://www.fanbox.cc/@artist/posts/7654321"),
            platform("fanbox", "7654321")
        );
        assert_eq!(p("https://fantia.jp/posts/111"), platform("fantia", "111"));
        assert_eq!(
            p("https://onlyfans.com/2644205705/may_sweetshot"),
            platform("onlyfans", "2644205705")
        );
        assert_eq!(p("https://fansly.com/post/555"), platform("fansly", "555"));
        assert_eq!(p("https://www.patreon.com/dmitrys"), None);
        assert_eq!(p("https://onlyfans.com/may_sweetshot"), None);
        assert_eq!(p("https://example.com/posts/1"), None);
    }

    #[test]
    fn recognises_our_sites() {
        let t = |site, service: &str, c: &str, id: &str| {
            Some(SourceRef::Ours(LinkTarget {
                site,
                service: service.into(),
                creator_id: c.into(),
                post_id: id.into(),
            }))
        };
        assert_eq!(
            p("https://pawchive.pw/patreon/user/9078764/post/173428608"),
            t(SiteId::Pawchive, "patreon", "9078764", "173428608")
        );
        assert_eq!(
            p("https://kemono.su/fanbox/user/1/post/2"),
            t(SiteId::Kemono, "fanbox", "1", "2")
        );
        assert_eq!(
            p("https://cum.st/creators/onlyfans/9/dm/abc-def"),
            t(SiteId::Cumst, "onlyfans", "9", "dm-abc-def")
        );
        assert_eq!(p("https://kemono.cr/patreon/user/1"), None);
    }
}
