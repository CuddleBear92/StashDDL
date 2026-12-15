//! "Is this site usable right now?" check for the Settings page: the API,
//! a thumbnail, and an actual file download from the file servers.

use std::sync::Arc;
use std::time::Instant;

use reqwest::Method;
use serde::Serialize;

use crate::core::Core;
use crate::sites::{Family, PostQuery, SiteId};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckStep {
    pub name: &'static str,
    pub ok: bool,
    pub ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteCheck {
    pub site: SiteId,
    pub steps: Vec<CheckStep>,
    /// All steps passed: browsing and downloading work.
    pub ok: bool,
}

fn step(name: &'static str, t: Instant, r: std::result::Result<String, String>) -> CheckStep {
    let ms = t.elapsed().as_millis() as u64;
    match r {
        Ok(detail) => CheckStep {
            name,
            ok: true,
            ms,
            detail,
        },
        Err(detail) => CheckStep {
            name,
            ok: false,
            ms,
            detail,
        },
    }
}

pub async fn check_site(core: &Arc<Core>, site: SiteId) -> SiteCheck {
    let mut steps = Vec::new();

    // 1. The site answers its API (uncached).
    let t = Instant::now();
    let path = match site.family() {
        Family::Kemono => "/api/v1/posts",
        Family::OnlyHaven => "/api/v1/posts?n=5",
    };
    let url = format!("{}{}", core.http.base(site), path);
    let api = core.http.api(site, Method::GET, &url, None).await;
    let api_ok = api.is_ok();
    steps.push(step(
        "Website & API",
        t,
        match api {
            Ok(r) => Ok(format!("{} answered {}", core.http.host(site), r.status())),
            Err(e) => Err(e.to_string()),
        },
    ));
    if !api_ok {
        record(core, site, &steps);
        return SiteCheck {
            site,
            steps,
            ok: false,
        };
    }

    // Recent posts to test with.
    let posts = match core.posts(site, &PostQuery::default()).await {
        Ok(p) => p.items,
        Err(e) => {
            steps.push(step("Recent posts", Instant::now(), Err(e.to_string())));
            record(core, site, &steps);
            return SiteCheck {
                site,
                steps,
                ok: false,
            };
        }
    };

    // 2. A thumbnail loads.
    let t = Instant::now();
    let thumb = posts
        .iter()
        .flat_map(|p| {
            p.files
                .iter()
                .filter_map(|f| f.thumb_url.clone())
                .chain(p.cover_url.clone())
        })
        .next();
    steps.push(step(
        "Thumbnails",
        t,
        match thumb {
            None => Err("no recent post has a thumbnail".into()),
            Some(u) => match core.http.send(core.http.client().get(&u)).await {
                Ok(r) if r.status().is_success() => {
                    Ok(format!("{} answered {}", host(&u), r.status()))
                }
                Ok(r) => Err(format!("{} answered {}", host(&u), r.status())),
                Err(e) => Err(format!("{} didn't respond ({e})", host(&u))),
            },
        },
    ));

    // 3. A real file downloads from the file servers.
    let t = Instant::now();
    let mut file_url = None;
    for p in posts
        .iter()
        .filter(|p| !p.files.is_empty() || site.files_need_detail())
        .take(8)
    {
        let files = if site.files_need_detail() {
            match core.post(site, &p.service, &p.creator_id, &p.id).await {
                Ok(d) => d.files,
                Err(_) => continue,
            }
        } else {
            p.files.clone()
        };
        if let Some(f) = files.into_iter().next() {
            file_url = Some(f.url);
            break;
        }
    }
    steps.push(step(
        "File download",
        t,
        match file_url {
            None => Err("no recent post has a downloadable file".into()),
            Some(u) => match crate::download::probe_file(core, &u).await {
                Ok((server, bytes, secs)) => Ok(format!(
                    "{server}: got {} KB in {:.1}s ({}/s)",
                    bytes / 1024,
                    secs,
                    crate::health::rate(bytes as f64 / secs.max(0.001))
                )),
                Err(e) => Err(e.to_string()),
            },
        },
    ));

    let ok = steps.iter().all(|s| s.ok);
    record(core, site, &steps);
    SiteCheck { site, steps, ok }
}

/// What the check says about the site's file servers, for load sharing:
/// the file download step, or the step that stopped the check.
fn record(core: &Core, site: SiteId, steps: &[CheckStep]) {
    let file = steps.iter().find(|s| s.name == "File download");
    let (ok, detail) = match file {
        Some(s) => (s.ok, s.detail.clone()),
        None => (
            false,
            steps
                .iter()
                .find(|s| !s.ok)
                .map(|s| format!("{}: {}", s.name, s.detail))
                .unwrap_or_default(),
        ),
    };
    core.mirrors.set_health(site, ok, detail, true);
    core.emit_health();
}

fn host(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or(url)
}

pub fn rate(bps: f64) -> String {
    if bps >= 1_048_576.0 {
        format!("{:.1} MB", bps / 1_048_576.0)
    } else {
        format!("{:.0} KB", bps / 1024.0)
    }
}
