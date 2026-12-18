//! Release builds in progress on GitHub Actions, so the app can show that a
//! new version is on its way (and install it as soon as it's published).
//!
//! The runs list is fetched at most once a minute with the ETag of the last
//! answer: an unchanged list comes back as 304, which GitHub doesn't count
//! against the 60-an-hour limit for anonymous requests.

use std::sync::Mutex;

use serde::Serialize;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::http::Http;
use crate::updates::REPO;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BuildRun {
    /// The run number, which is the release's patch version.
    pub number: u64,
    pub version: String,
    /// The commit message's first line.
    pub title: String,
    /// "queued", "pending" (waiting for the run before it), "in_progress",
    /// or "completed".
    pub status: String,
    pub conclusion: Option<String>,
    /// Unix seconds.
    pub started_at: i64,
    pub updated_at: i64,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BuildStatus {
    /// Unfinished release builds newer than this app, oldest first.
    pub building: Vec<BuildRun>,
    /// Finished release builds newer than this app that succeeded.
    pub published: Vec<BuildRun>,
    /// How long a successful build usually takes (median of recent ones).
    pub typical_secs: Option<i64>,
    /// Set when GitHub couldn't be asked (offline, rate limit).
    pub error: Option<String>,
}

struct Cache {
    etag: Option<String>,
    runs: Vec<BuildRun>,
    /// Don't ask again before this (unix seconds), e.g. after a rate limit.
    not_before: i64,
    /// The list is for the testing channel (main and feature/testing).
    testing: bool,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    etag: None,
    runs: Vec::new(),
    not_before: 0,
    testing: false,
});

fn ts(v: &Value) -> i64 {
    v.as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp())
        .unwrap_or(0)
}

fn parse_runs(v: &Value, major_minor: &str, testing: bool) -> Vec<BuildRun> {
    v["workflow_runs"]
        .as_array()
        .map(|a| {
            a.iter()
                // Release builds only: pushes to main (and on the testing
                // channel, to feature/testing).
                .filter(|r| {
                    r["event"] == "push"
                        && (r["head_branch"] == "main" || (testing && r["head_branch"] == "feature/testing"))
                })
                .filter_map(|r| {
                    let number = r["run_number"].as_u64()?;
                    Some(BuildRun {
                        number,
                        version: format!("{major_minor}.{number}"),
                        title: r["display_title"]
                            .as_str()
                            .unwrap_or("")
                            .lines()
                            .next()
                            .unwrap_or("")
                            .to_string(),
                        status: r["status"].as_str().unwrap_or("").to_string(),
                        conclusion: r["conclusion"].as_str().map(str::to_string),
                        started_at: ts(&r["run_started_at"]),
                        updated_at: ts(&r["updated_at"]),
                        url: r["html_url"].as_str().unwrap_or("").to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What `runs` says relative to the running version (`0.1.42`).
pub fn summarize(runs: &[BuildRun], current: &str) -> BuildStatus {
    let mine = current
        .rsplit('.')
        .next()
        .and_then(|p| p.parse::<u64>().ok())
        .unwrap_or(0);
    let newer = |r: &&BuildRun| r.number > mine;
    let mut building: Vec<BuildRun> = runs
        .iter()
        .filter(newer)
        .filter(|r| r.status != "completed")
        .cloned()
        .collect();
    building.sort_by_key(|r| r.number);
    let mut published: Vec<BuildRun> = runs
        .iter()
        .filter(newer)
        .filter(|r| r.status == "completed" && r.conclusion.as_deref() == Some("success"))
        .cloned()
        .collect();
    published.sort_by_key(|r| r.number);
    let mut took: Vec<i64> = runs
        .iter()
        .filter(|r| r.conclusion.as_deref() == Some("success") && r.started_at > 0)
        .map(|r| r.updated_at - r.started_at)
        .filter(|&d| d > 0)
        .collect();
    took.sort_unstable();
    BuildStatus {
        building,
        published,
        typical_secs: took.get(took.len() / 2).copied(),
        error: None,
    }
}

/// The release builds GitHub knows about, refreshed at most once a minute.
pub async fn status(http: &Http, current: &str, testing: bool) -> BuildStatus {
    let major_minor = current.rsplit_once('.').map(|(a, _)| a).unwrap_or("0.1");
    let now = crate::db::now();
    let (etag, wait) = {
        let mut c = CACHE.lock().unwrap();
        if c.testing != testing {
            // The channel changed: a different list.
            c.testing = testing;
            c.etag = None;
            c.runs.clear();
            c.not_before = 0;
        }
        (c.etag.clone(), c.not_before > now)
    };
    let mut error = None;
    if !wait && !http.network.is_paused() {
        match fetch(http, etag.as_deref(), testing).await {
            Ok(Fetched::Changed { runs, etag, low_quota_reset }) => {
                let mut c = CACHE.lock().unwrap();
                c.runs = parse_runs(&runs, major_minor, testing);
                c.etag = etag;
                c.not_before = (now + 55).max(low_quota_reset.unwrap_or_default());
            }
            Ok(Fetched::Same) => CACHE.lock().unwrap().not_before = now + 55,
            Ok(Fetched::Limited(until)) => {
                CACHE.lock().unwrap().not_before = until;
                error = Some("GitHub's limit for anonymous requests was reached".to_string());
            }
            Err(e) => {
                CACHE.lock().unwrap().not_before = now + 120;
                error = Some(e.to_string());
            }
        }
    }
    let runs = CACHE.lock().unwrap().runs.clone();
    BuildStatus {
        error,
        ..summarize(&runs, current)
    }
}

enum Fetched {
    Changed {
        runs: Value,
        etag: Option<String>,
        low_quota_reset: Option<i64>,
    },
    Same,
    /// Rate-limited until this time (unix seconds).
    Limited(i64),
}

async fn fetch(http: &Http, etag: Option<&str>, testing: bool) -> Result<Fetched> {
    let filter = if testing { "event=push&per_page=20" } else { "branch=main&per_page=12" };
    let mut req = http
        .client()
        .get(format!(
            "https://api.github.com/repos/{REPO}/actions/workflows/build.yml/runs?{filter}"
        ))
        .header("User-Agent", "StashDDL")
        .header("Accept", "application/vnd.github+json");
    if let Some(e) = etag {
        req = req.header("If-None-Match", e);
    }
    let resp = http.send(req).await?;
    let status = resp.status().as_u16();
    let header = |name: &str| {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    if status == 304 {
        return Ok(Fetched::Same);
    }
    if status == 403 || status == 429 {
        let reset = header("x-ratelimit-reset")
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or_else(|| crate::db::now() + 600);
        return Ok(Fetched::Limited(reset));
    }
    if !(200..300).contains(&status) {
        return Err(Error::other(format!("GitHub answered {status}")));
    }
    let etag = header("etag");
    // Few anonymous requests left this hour: slow down until the reset.
    let low = header("x-ratelimit-remaining")
        .and_then(|s| s.parse::<i64>().ok())
        .is_some_and(|n| n < 5);
    let low_quota_reset = if low {
        header("x-ratelimit-reset").and_then(|s| s.parse::<i64>().ok())
    } else {
        None
    };
    Ok(Fetched::Changed { runs: resp.json().await?, etag, low_quota_reset })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(number: u64, status: &str, conclusion: Option<&str>, took: i64) -> BuildRun {
        BuildRun {
            number,
            version: format!("0.1.{number}"),
            title: String::new(),
            status: status.into(),
            conclusion: conclusion.map(str::to_string),
            started_at: 1000,
            updated_at: 1000 + took,
            url: String::new(),
        }
    }

    #[test]
    fn only_newer_builds_count() {
        let runs = vec![
            run(46, "pending", None, 0),
            run(45, "completed", Some("cancelled"), 400),
            run(44, "in_progress", None, 0),
            run(43, "completed", Some("success"), 600),
            run(42, "completed", Some("success"), 800),
            run(41, "completed", Some("success"), 700),
        ];
        let s = summarize(&runs, "0.1.42");
        assert_eq!(
            s.building.iter().map(|r| r.number).collect::<Vec<_>>(),
            [44, 46]
        );
        assert_eq!(
            s.published.iter().map(|r| r.number).collect::<Vec<_>>(),
            [43]
        );
        assert_eq!(s.typical_secs, Some(700));
        assert!(summarize(&runs, "0.1.46").building.is_empty());
    }
}
