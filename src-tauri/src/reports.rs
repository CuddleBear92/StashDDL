//! Reporting broken posts to the site they're on, so the site re-imports
//! them: files its CDN won't serve, files another site's copy of the post
//! has, and download links that are dead (removed, taken down).
//!
//!   Kemono, Coomer, Pawchive: POST /api/v1/{service}/user/{id}/post/{post}/flag
//!     (flags the post for re-import; no text; 409 when already flagged)
//!   cum.st: POST /api/v1/flags {itemType: "post", service,
//!     creatorExternalId, externalId, reason} (reason: up to 500 characters)
//!
//! Both need the account to be signed in. Each post is reported once per
//! site; problems found before it's sent are added to its text. Off unless
//! turned on in Settings.

use std::sync::Arc;
use std::time::Duration;

use reqwest::Method;
use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::json;

use crate::core::Core;
use crate::error::{Error, Result};
use crate::sites::SiteId;

/// cum.st's limit on a report's text.
const MAX_REASON: usize = 500;
/// Time between two reports to the same site.
const PACE: Duration = Duration::from_secs(20);

static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// What's wrong with a post, in simple terms for the site's moderators.
#[derive(Debug, Clone)]
pub enum Problem {
    /// A file the site's own server won't give (404).
    DeadFile { name: String, why: String },
    /// Files another site's copy of the post has.
    MissingFiles { other: SiteId, names: Vec<String> },
    /// A download link in the post that's gone.
    DeadLink { url: String, why: String },
    /// The files are only low-resolution previews: the same files as
    /// `other`'s copy, which that site says are previews.
    PreviewOnly { other: SiteId },
}

impl Problem {
    fn text(&self) -> String {
        match self {
            Problem::DeadFile { name, why } => format!("The file \"{name}\" can't be downloaded from your server ({why})."),
            Problem::MissingFiles { other, names } => {
                let list: Vec<&str> = names.iter().take(8).map(String::as_str).collect();
                let more = names.len().saturating_sub(list.len());
                format!(
                    "This post is missing {} file{} that the same post has on {}: {}{}.",
                    names.len(),
                    if names.len() == 1 { "" } else { "s" },
                    other.label(),
                    list.join(", "),
                    if more > 0 { format!(" and {more} more") } else { String::new() }
                )
            }
            Problem::DeadLink { url, why } => format!("The download link {url} is dead ({why})."),
            Problem::PreviewOnly { other } => format!(
                "Only low-resolution previews of this post's files were imported, not the full files ({} has the same files and marks them as previews).",
                other.label()
            ),
        }
    }
}

/// One report, for the list in Settings.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub post_id: String,
    pub reason: String,
    /// pending | sent | already | failed
    pub status: String,
    pub error: Option<String>,
    pub created_at: i64,
    pub sent_at: Option<i64>,
}

fn clip(s: &str) -> String {
    if s.chars().count() <= MAX_REASON {
        return s.to_string();
    }
    let mut out: String = s.chars().take(MAX_REASON - 1).collect();
    out.push('…');
    out
}

/// A dead download as a problem to report: the site's own file that's 404,
/// or an outside link that's removed or taken down. None for errors that
/// may pass (busy servers, quotas, network trouble).
pub fn problem_for_failed_download(url: &str, name: &str, e: &Error) -> Option<Problem> {
    let gone_status = |s: u16| matches!(s, 404 | 410 | 451);
    let why = match e {
        Error::NotFound => "404 not found".to_string(),
        Error::Api { status, .. } if gone_status(*status) => {
            if *status == 451 { "blocked for legal reasons".into() } else { format!("HTTP {status}") }
        }
        e => {
            let m = e.to_string();
            let l = m.to_lowercase();
            if crate::external::detect(url).is_some()
                && ["removed", "taken down", "dmca", "copyright", "not found", "no longer available", "deleted"]
                    .iter()
                    .any(|w| l.contains(w))
            {
                m
            } else {
                return None;
            }
        }
    };
    Some(if crate::external::detect(url).is_some() {
        Problem::DeadLink { url: url.to_string(), why }
    } else {
        Problem::DeadFile { name: name.to_string(), why }
    })
}

impl Core {
    /// Queue a report for a post (when turned on). A post already reported
    /// to that site isn't reported again; one not sent yet gets the new
    /// problem added to its text.
    pub fn report_problem(&self, site: SiteId, service: &str, creator_id: &str, post_id: &str, problem: Problem) {
        if !self.settings().report_broken {
            return;
        }
        // A site that said itself it has only previews knows its files are
        // missing.
        if matches!(problem, Problem::DeadFile { .. })
            && self.preview_of(site, service, creator_id, post_id).is_some_and(|p| p.same_as.is_none())
        {
            return;
        }
        if let Err(e) = self.add_report(site, service, creator_id, post_id, &problem.text()) {
            log::warn!("report for {}/{post_id}: {e}", site.as_str());
        }
        WAKE.notify_one();
    }

    fn add_report(&self, site: SiteId, service: &str, creator_id: &str, post_id: &str, text: &str) -> Result<()> {
        let conn = self.db.conn()?;
        let old: Option<(String, String)> = conn
            .query_row(
                "SELECT status, reason FROM post_reports WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                params![site.as_str(), service, creator_id, post_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match old {
            None => {
                conn.execute(
                    "INSERT INTO post_reports (site, service, creator_id, post_id, reason, status, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6)",
                    params![site.as_str(), service, creator_id, post_id, clip(text), now()],
                )?;
            }
            Some((status, reason)) if status == "pending" && !reason.contains(text) => {
                conn.execute(
                    "UPDATE post_reports SET reason = ?5 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                    params![site.as_str(), service, creator_id, post_id, clip(&format!("{reason} {text}"))],
                )?;
            }
            Some(_) => {}
        }
        Ok(())
    }

    /// The latest reports, newest first.
    pub fn reports(&self, limit: i64) -> Result<Vec<Report>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare(
            "SELECT site, service, creator_id, post_id, reason, status, error, created_at, sent_at
             FROM post_reports ORDER BY created_at DESC LIMIT ?1",
        )?;
        let rows = st.query_map([limit], |r| {
            Ok((
                r.get::<_, String>(0)?,
                Report {
                    site: SiteId::Kemono,
                    service: r.get(1)?,
                    creator_id: r.get(2)?,
                    post_id: r.get(3)?,
                    reason: r.get(4)?,
                    status: r.get(5)?,
                    error: r.get(6)?,
                    created_at: r.get(7)?,
                    sent_at: r.get(8)?,
                },
            ))
        })?;
        Ok(rows
            .flatten()
            .filter_map(|(s, mut r)| {
                r.site = SiteId::parse(&s).ok()?;
                Some(r)
            })
            .collect())
    }

    /// Send a report that failed (or waits for a sign-in) again.
    pub fn retry_reports(&self) -> Result<()> {
        self.db.conn()?.execute("UPDATE post_reports SET status = 'pending', error = NULL WHERE status = 'failed'", [])?;
        WAKE.notify_one();
        Ok(())
    }

    /// Posts that differ between sites: files other copies have that one
    /// copy lacks (by name; hash-named pictures aren't compared).
    pub fn report_missing_files(&self, service: &str, copies: &[(SiteId, String, &crate::sites::Post)]) {
        if copies.len() < 2 || !self.settings().report_broken {
            return;
        }
        let names = |p: &crate::sites::Post| -> std::collections::HashSet<String> {
            p.files
                .iter()
                .filter(|f| !crate::allsites::hash_named(f))
                .map(|f| f.name.to_lowercase())
                .collect()
        };
        for (site, cid, post) in copies {
            let mine = names(post);
            // Only a copy with fewer files than another: sites may name
            // a few files differently.
            for (other, _, theirs) in copies.iter().filter(|(s, _, p)| s != site && p.files.len() > post.files.len()) {
                let missing: Vec<String> = theirs
                    .files
                    .iter()
                    .filter(|f| !crate::allsites::hash_named(f) && !mine.contains(&f.name.to_lowercase()))
                    .map(|f| f.name.clone())
                    .collect();
                if !missing.is_empty() {
                    self.report_problem(*site, service, cid, &post.id, Problem::MissingFiles { other: *other, names: missing });
                    break;
                }
            }
        }
    }
}

async fn send(core: &Core, r: &Report) -> Result<&'static str> {
    let http = &core.http;
    let base = http.base(r.site);
    let res = match r.site {
        SiteId::Cumst => {
            let body = json!({
                "itemType": "post",
                "service": r.service,
                "creatorExternalId": r.creator_id,
                "externalId": r.post_id,
                "reason": r.reason,
            });
            http.api(r.site, Method::POST, &format!("{base}/api/v1/flags"), Some(&body)).await
        }
        _ => {
            let url = format!("{base}/api/v1/{}/user/{}/post/{}/flag", r.service, r.creator_id, r.post_id);
            http.api(r.site, Method::POST, &url, None).await
        }
    };
    match res {
        Ok(_) => Ok("sent"),
        Err(Error::Api { status: 409, .. }) => Ok("already"),
        Err(e) => Err(e),
    }
}

async fn round(core: &Arc<Core>) -> Result<usize> {
    let pending: Vec<Report> = core.reports(500)?.into_iter().filter(|r| r.status == "pending").collect();
    let mut sent = 0;
    let mut last: std::collections::HashMap<SiteId, std::time::Instant> = Default::default();
    for r in pending.iter().rev() {
        if core.http.network.is_paused() || !core.settings().report_broken {
            break;
        }
        // Signed out: waits until the account is signed in.
        if !core.http.has_session(r.site) {
            continue;
        }
        if let Some(t) = last.get(&r.site) {
            let left = PACE.saturating_sub(t.elapsed());
            if !left.is_zero() {
                tokio::time::sleep(left).await;
            }
        }
        let outcome = send(core, r).await;
        if matches!(&outcome, Err(Error::NetworkPaused)) { break; }
        last.insert(r.site, std::time::Instant::now());
        let (status, error) = match &outcome {
            Ok(s) => (*s, None),
            Err(Error::Unauthorized(_)) => ("pending", Some("Sign in to the site to send it".to_string())),
            Err(e) => ("failed", Some(e.to_string())),
        };
        if status != "pending" {
            sent += 1;
        }
        log::info!("report {}/{}/{}: {status}", r.site.as_str(), r.creator_id, r.post_id);
        core.db.conn()?.execute(
            "UPDATE post_reports SET status = ?5, error = ?6, sent_at = CASE WHEN ?5 IN ('sent', 'already') THEN ?7 ELSE sent_at END
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
            params![r.site.as_str(), r.service, r.creator_id, r.post_id, status, error, now()],
        )?;
        if matches!(outcome, Err(Error::Unauthorized(_))) {
            // Don't try the rest of that site's reports this round.
            last.insert(r.site, std::time::Instant::now() + Duration::from_secs(3600));
        }
    }
    Ok(sent)
}

pub fn spawn(core: Arc<Core>) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(90)).await;
        loop {
            if !core.http.network.is_paused() && core.settings().report_broken {
                if let Err(e) = round(&core).await {
                    log::info!("reports: {e}");
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(1800), WAKE.notified()).await;
            // Gather a few problems of the same post before sending.
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dead_downloads_become_problems() {
        let p = problem_for_failed_download("https://n1.kemono.cr/data/a.jpg", "a.jpg", &Error::NotFound);
        assert!(matches!(p, Some(Problem::DeadFile { .. })));
        let p = problem_for_failed_download("https://mega.nz/file/abc#key", "x.zip", &Error::other("MEGA: the file was taken down or blocked"));
        assert!(matches!(p, Some(Problem::DeadLink { .. })));
        assert!(problem_for_failed_download("https://mega.nz/file/abc#key", "x.zip", &Error::other("over quota")).is_none());
        assert!(problem_for_failed_download("https://n1.kemono.cr/data/a.jpg", "a.jpg", &Error::Unreachable("x".into())).is_none());
        let t = Problem::MissingFiles { other: SiteId::Pawchive, names: vec!["a.png".into(), "b.png".into()] }.text();
        assert_eq!(t, "This post is missing 2 files that the same post has on Pawchive: a.png, b.png.");
        assert_eq!(clip(&"x".repeat(600)).chars().count(), 500);
    }
}
