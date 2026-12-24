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
        if seg(0) == "creators" && seg(3) == "post" && !seg(4).is_empty() {
            return Some(SourceRef::Ours(LinkTarget {
                site,
                service: seg(1).into(),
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
        // <creator>.gumroad.com/l/<product>, gumroad.com/l/<product>
        h if (h == "gumroad.com" || h.ends_with(".gumroad.com")) && seg(0) == "l" && !seg(1).is_empty() => {
            platform("gumroad", seg(1).into())
        }
        // dlsite.com/…/work/=/product_id/RJ123456.html
        h if h.ends_with("dlsite.com") => {
            let i = segs.iter().position(|s| s == "product_id")?;
            platform("dlsite", segs.get(i + 1)?.trim_end_matches(".html").into())
        }
        "afdian.com" | "afdian.net" | "ifdian.net" if seg(0) == "p" && !seg(1).is_empty() => {
            platform("afdian", seg(1).into())
        }
        _ => None,
    }
}

/// The creator a platform post link names besides the post, when it does
/// (patreon.com/<vanity>/posts/…, onlyfans.com/<post>/<username>,
/// <creator>.fanbox.cc/posts/…, boosty.to/<creator>/posts/…).
pub fn post_link_creator(url: &str, configured: &dyn Fn(SiteId) -> String) -> Option<CreatorRef> {
    let (host, segs) = split_url(url)?;
    if host == "onlyfans.com" && segs.len() >= 2 && segs[0].chars().all(|c| c.is_ascii_digit()) {
        return Some(CreatorRef::Platform { service: "onlyfans".into(), id: Some(segs[1].clone()), name: None });
    }
    if host == "patreon.com" && segs.first().is_some_and(|s| s == "posts") {
        return None;
    }
    parse_creator(url, configured)
}

/// A creator a URL points at, before looking them up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreatorRef {
    /// A creator page on one of our sites.
    Ours { site: SiteId, service: String, creator_id: String },
    /// A creator on a source platform, by the id the sites use for them, or
    /// by name (their handle there) when the URL doesn't hold that id.
    Platform { service: String, id: Option<String>, name: Option<String> },
}

/// Recognise creator links: our sites' creator pages, and creator pages on
/// the platforms (Patreon, Fanbox, OnlyFans, …).
pub fn parse_creator(url: &str, configured: &dyn Fn(SiteId) -> String) -> Option<CreatorRef> {
    let (host, segs) = split_url(url)?;
    let seg = |i: usize| segs.get(i).map(String::as_str).unwrap_or("");
    if let Some(site) = our_site_for_host(&host, configured) {
        // /{service}/user/{id}, cum.st /creators/{service}/{id}
        if seg(1) == "user" && !seg(2).is_empty() {
            return Some(CreatorRef::Ours { site, service: seg(0).into(), creator_id: seg(2).into() });
        }
        if seg(0) == "creators" && !seg(2).is_empty() {
            return Some(CreatorRef::Ours { site, service: seg(1).into(), creator_id: seg(2).into() });
        }
        return None;
    }
    let query = url.split_once('?').map(|x| x.1).unwrap_or("");
    let param = |k: &str| {
        query
            .split(['&', '#'])
            .find_map(|kv| kv.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let by_id = |service: &str, id: &str| {
        (!id.is_empty()).then(|| CreatorRef::Platform { service: service.into(), id: Some(id.into()), name: None })
    };
    let by_name = |service: &str, name: &str| {
        let name = name.trim_start_matches('@');
        (!name.is_empty()).then(|| CreatorRef::Platform {
            service: service.into(),
            id: None,
            name: Some(name.into()),
        })
    };
    // Paths that are site pages, not creators.
    let reserved = |s: &str| {
        matches!(
            s,
            "" | "home" | "login" | "signup" | "search" | "explore" | "settings" | "messages" | "my" | "notifications"
        )
    };
    match host.as_str() {
        // patreon.com/user?u=123, patreon.com/<vanity>, patreon.com/c/<vanity>
        "patreon.com" => {
            if let Some(u) = param("u") {
                return by_id("patreon", &u);
            }
            let v = if seg(0) == "c" || seg(0) == "cw" { seg(1) } else { seg(0) };
            if reserved(v) || v == "posts" || v == "user" {
                return None;
            }
            by_name("patreon", v)
        }
        // <creator>.fanbox.cc, fanbox.cc/@creator
        h if h.ends_with(".fanbox.cc") => by_name("fanbox", h.trim_end_matches(".fanbox.cc")),
        "fanbox.cc" if seg(0).starts_with('@') => by_name("fanbox", seg(0)),
        "fantia.jp" if seg(0) == "fanclubs" => by_id("fantia", seg(1)),
        // The sites use the OnlyFans username as the id.
        "onlyfans.com" if !reserved(seg(0)) && !seg(0).chars().all(|c| c.is_ascii_digit()) => by_id("onlyfans", seg(0)),
        "fansly.com" if !reserved(seg(0)) && seg(0) != "post" => by_name("fansly", seg(0)),
        "subscribestar.com" | "subscribestar.adult" if !reserved(seg(0)) && seg(0) != "posts" => {
            by_id("subscribestar", seg(0))
        }
        "boosty.to" if !reserved(seg(0)) => by_id("boosty", seg(0)),
        h if h.ends_with(".gumroad.com") => by_name("gumroad", h.trim_end_matches(".gumroad.com")),
        "afdian.com" | "afdian.net" | "ifdian.net" if seg(0) == "a" => by_name("afdian", seg(1)),
        // dlsite.com/…/maker_id/RG12345.html
        h if h.ends_with("dlsite.com") => {
            let i = segs.iter().position(|s| s == "maker_id")?;
            by_id("dlsite", segs.get(i + 1)?.trim_end_matches(".html"))
        }
        "discord.com" | "discordapp.com" if seg(0) == "channels" && seg(1).chars().all(|c| c.is_ascii_digit()) => {
            by_id("discord", seg(1))
        }
        "candfans.jp" if !reserved(seg(0)) => by_name("candfans", seg(0)),
        _ => None,
    }
}

/// Where a pasted URL leads in the app.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenTarget {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    /// Set for a post; none for a creator.
    pub post_id: Option<String>,
}

impl crate::core::Core {
    /// The post or creator a URL is about: on one of our sites, or a post or
    /// creator page on a platform, looked up on the active sites (`prefer`
    /// first). None when it's neither, or no site has it.
    pub async fn open_link(
        self: &std::sync::Arc<Self>,
        url: &str,
        prefer: Option<SiteId>,
    ) -> crate::error::Result<Option<OpenTarget>> {
        if let Some(target) = crate::deeplink::target(url) {
            return Ok(Some(target));
        }
        let host = |s| self.http.host(s);
        let settings = self.settings();
        let mut order: Vec<SiteId> = SiteId::ALL.iter().copied().filter(|s| settings.site_enabled(*s)).collect();
        if let Some(p) = prefer {
            order.sort_by_key(|s| *s != p);
        }
        match parse(url, &host) {
            Some(SourceRef::Ours(t)) => {
                return Ok(Some(OpenTarget {
                    site: t.site,
                    service: t.service,
                    creator_id: t.creator_id,
                    post_id: Some(t.post_id),
                }))
            }
            Some(SourceRef::Platform { service, post_id }) => {
                // Stored already (no request).
                if let Some(t) = self.stored_post_target(&service, &post_id, &order)? {
                    return Ok(Some(t));
                }
                for site in order.iter().copied() {
                    if !site.has_post_lookup() || !site.services().contains(&service.as_str()) {
                        continue;
                    }
                    if let Ok(Some(cid)) = crate::sites::kemono::lookup_post(&self.http, site, &service, &post_id).await {
                        return Ok(Some(OpenTarget { site, service, creator_id: cid, post_id: Some(post_id) }));
                    }
                }
                // The sites without a lookup by post (Pawchive, cum.st), or
                // one that doesn't have it: the creator the link names, and
                // the post on their page there, else their page.
                let Some(CreatorRef::Platform { service: cs, id, name }) = post_link_creator(url, &host) else {
                    return Ok(None);
                };
                if cs != service {
                    return Ok(None);
                }
                let mut page = None;
                for site in order.iter().copied() {
                    let Some(t) = self.find_platform_creator(&service, &id, &name, &[site]).await? else { continue };
                    if self.post(t.site, &service, &t.creator_id, &post_id).await.is_ok() {
                        return Ok(Some(OpenTarget { post_id: Some(post_id), ..t }));
                    }
                    page.get_or_insert(t);
                }
                return Ok(page);
            }
            None => {}
        }
        let (service, id, name) = match parse_creator(url, &host) {
            Some(CreatorRef::Ours { site, service, creator_id }) => {
                return Ok(Some(OpenTarget { site, service, creator_id, post_id: None }))
            }
            Some(CreatorRef::Platform { service, id, name }) => (service, id, name),
            None => return Ok(None),
        };
        self.find_platform_creator(&service, &id, &name, &order).await
    }

    /// A stored post with this platform post id, on the first site of
    /// `order` that has it.
    fn stored_post_target(&self, service: &str, post_id: &str, order: &[SiteId]) -> crate::error::Result<Option<OpenTarget>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached("SELECT site, creator_id FROM posts WHERE service = ?1 AND id = ?2")?;
        let found: Vec<(String, String)> = st
            .query_map([service, post_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .flatten()
            .collect();
        Ok(order.iter().find_map(|s| {
            let (_, cid) = found.iter().find(|(x, _)| x == s.as_str())?;
            Some(OpenTarget { site: *s, service: service.into(), creator_id: cid.clone(), post_id: Some(post_id.into()) })
        }))
    }

    /// A platform creator (by id or handle) on the first site of `order`
    /// that has them.
    async fn find_platform_creator(
        self: &std::sync::Arc<Self>,
        service: &str,
        id: &Option<String>,
        name: &Option<String>,
        order: &[SiteId],
    ) -> crate::error::Result<Option<OpenTarget>> {
        let service = service.to_string();
        for site in order.iter().copied() {
            if !site.services().contains(&service.as_str()) {
                continue;
            }
            let found = if site.has_creator_index() {
                let _ = self.ensure_index(site).await;
                let conn = self.db.conn()?;
                conn.query_row(
                    "SELECT id FROM creators WHERE site = ?1 AND service = ?2
                       AND (id = ?3 OR name = ?4 COLLATE NOCASE OR display_name = ?4 COLLATE NOCASE)
                     ORDER BY id = ?3 DESC, favorited DESC LIMIT 1",
                    r2d2_sqlite::rusqlite::params![site.as_str(), service, id.as_deref().unwrap_or(""), name.as_deref().unwrap_or("\u{0}")],
                    |r| r.get::<_, String>(0),
                )
                .ok()
            } else {
                // No local index (cum.st): the site's own search.
                let q = crate::sites::CreatorQuery {
                    q: id.clone().or(name.clone()),
                    service: Some(service.clone()),
                    limit: 20,
                    ..Default::default()
                };
                self.search_creators(site, q).await.ok().and_then(|page| {
                    page.items
                        .into_iter()
                        .find(|c| {
                            id.as_deref() == Some(c.id.as_str())
                                || name.as_deref().is_some_and(|n| {
                                    c.name.eq_ignore_ascii_case(n)
                                        || c.display_name.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(n))
                                })
                                || id.as_deref().is_some_and(|n| c.name.eq_ignore_ascii_case(n))
                        })
                        .map(|c| c.id)
                })
            };
            if let Some(creator_id) = found {
                return Ok(Some(OpenTarget { site, service, creator_id, post_id: None }));
            }
        }
        Ok(None)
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
        assert_eq!(p("https://www.patreon.com/fugtrup/posts/animation-misty-169915478"), platform("patreon", "169915478"));
        assert_eq!(p("https://subscribestar.adult/posts/2063431"), platform("subscribestar", "2063431"));
        assert_eq!(p("https://someone.gumroad.com/l/abcde"), platform("gumroad", "abcde"));
        assert_eq!(p("https://www.dlsite.com/maniax/work/=/product_id/RJ01234567.html"), platform("dlsite", "RJ01234567"));
        assert_eq!(p("https://afdian.com/p/0a1b2c"), platform("afdian", "0a1b2c"));
        assert_eq!(p("https://boosty.to/someone/posts/1f2e-3d"), platform("boosty", "1f2e-3d"));
        let c = |u: &str| post_link_creator(u, &hosts);
        let plat = |svc: &str, id: Option<&str>, name: Option<&str>| {
            Some(CreatorRef::Platform { service: svc.into(), id: id.map(Into::into), name: name.map(Into::into) })
        };
        assert_eq!(c("https://www.patreon.com/fugtrup/posts/animation-misty-169915478"), plat("patreon", None, Some("fugtrup")));
        assert_eq!(c("https://onlyfans.com/2644205705/may_sweetshot"), plat("onlyfans", Some("may_sweetshot"), None));
        assert_eq!(c("https://abc.fanbox.cc/posts/1"), plat("fanbox", None, Some("abc")));
        assert_eq!(c("https://www.patreon.com/posts/x-1"), None);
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

    #[test]
    fn recognises_creator_links() {
        let c = |u: &str| parse_creator(u, &hosts);
        let plat = |svc: &str, id: Option<&str>, name: Option<&str>| {
            Some(CreatorRef::Platform { service: svc.into(), id: id.map(Into::into), name: name.map(Into::into) })
        };
        assert_eq!(
            c("https://pawchive.pw/patreon/user/19052037"),
            Some(CreatorRef::Ours { site: SiteId::Pawchive, service: "patreon".into(), creator_id: "19052037".into() })
        );
        assert_eq!(
            c("https://cum.st/creators/onlyfans/150261383"),
            Some(CreatorRef::Ours { site: SiteId::Cumst, service: "onlyfans".into(), creator_id: "150261383".into() })
        );
        assert_eq!(c("https://www.patreon.com/user?u=123"), plat("patreon", Some("123"), None));
        assert_eq!(c("https://www.patreon.com/mrpotatoparty/posts"), plat("patreon", None, Some("mrpotatoparty")));
        assert_eq!(c("https://www.patreon.com/c/someone"), plat("patreon", None, Some("someone")));
        assert_eq!(c("https://abc.fanbox.cc/"), plat("fanbox", None, Some("abc")));
        assert_eq!(c("https://www.fanbox.cc/@abc"), plat("fanbox", None, Some("abc")));
        assert_eq!(c("https://fantia.jp/fanclubs/1234"), plat("fantia", Some("1234"), None));
        assert_eq!(c("https://onlyfans.com/someone"), plat("onlyfans", Some("someone"), None));
        assert_eq!(c("https://fansly.com/someone/posts"), plat("fansly", None, Some("someone")));
        assert_eq!(c("https://boosty.to/someone"), plat("boosty", Some("someone"), None));
        assert_eq!(c("https://subscribestar.adult/someone"), plat("subscribestar", Some("someone"), None));
        assert_eq!(c("https://www.dlsite.com/maniax/circle/profile/=/maker_id/RG12345.html"), plat("dlsite", Some("RG12345"), None));
        assert_eq!(c("https://discord.com/channels/111/222"), plat("discord", Some("111"), None));
        assert_eq!(c("https://www.patreon.com/home"), None);
        assert_eq!(c("https://example.com/x"), None);
        // cum.st post links are posts.
        assert_eq!(
            parse("https://cum.st/creators/onlyfans/1/post/2", &hosts),
            Some(SourceRef::Ours(LinkTarget { site: SiteId::Cumst, service: "onlyfans".into(), creator_id: "1".into(), post_id: "2".into() }))
        );
    }
}
