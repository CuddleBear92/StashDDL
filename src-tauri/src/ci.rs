//! Release builds in progress on GitHub Actions, so the app can show that a
//! new version is on its way (and install it as soon as it's published).
//!
//! The runs list is fetched at most once a minute with the ETag of the last
//! answer. GitHub does not count authenticated 304 responses toward the
//! primary rate limit. With a token, at most one active run's platform
//! jobs are also refreshed per poll, using a separate ETag.

use std::{collections::BTreeMap, sync::Mutex};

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
    /// Current native package step, if GitHub reports it.
    pub step: Option<String>,
    #[serde(skip)]
    id: u64,
    #[serde(skip)]
    attempt: u64,
}

impl BuildRun {
    fn key(&self) -> (u64, u64) {
        (self.id, self.attempt)
    }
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
    /// The platform displayed in building, if tracking individual jobs.
    pub platform: Option<&'static str>,
    /// Keep checking the signed updater during publication or other jobs.
    pub release_check_number: Option<u64>,
    /// Set when GitHub couldn't be asked (offline, rate limit).
    pub error: Option<String>,
}

#[derive(Default)]
struct JobDetails {
    etag: Option<String>,
    package: Option<PackageJob>,
}

#[derive(Debug)]
struct PackageJob {
    status: String,
    started_at: i64,
    step: Option<String>,
}

#[derive(Default)]
struct Cache {
    etag: Option<String>,
    runs: Vec<BuildRun>,
    jobs: BTreeMap<(u64, u64), JobDetails>,
    /// Don't ask again before this (unix seconds), e.g. after a rate limit.
    not_before: i64,
    /// The list is for the testing channel (main and feature/testing).
    testing: bool,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    etag: None,
    runs: Vec::new(),
    jobs: BTreeMap::new(),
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
                        step: None,
                        id: r["id"].as_u64().unwrap_or_default(),
                        attempt: r["run_attempt"].as_u64().unwrap_or(1),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn build_number(current: &str) -> u64 {
    current
        .rsplit('.')
        .next()
        .and_then(|p| p.parse::<u64>().ok())
        .unwrap_or(0)
}

/// What `runs` says relative to the running version (`0.1.42`).
pub fn summarize(runs: &[BuildRun], current: &str) -> BuildStatus {
    let mine = build_number(current);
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
    let release_check_number = building.iter()
        .filter(|r| r.status == "in_progress")
        .map(|r| r.number)
        .max();
    BuildStatus {
        building,
        published,
        typical_secs: took.get(took.len() / 2).copied(),
        release_check_number,
        ..BuildStatus::default()
    }
}

fn platform() -> Option<(&'static str, &'static str)> {
    match std::env::consts::OS {
        "windows" => Some(("Windows", "Build (windows) / Package")),
        "linux" => Some(("Linux", "Build (linux) / Package")),
        "macos" => Some(("macOS", "Build (macos release) / Package")),
        _ => None,
    }
}

fn package_job(body: &Value, job_name: &str) -> Option<PackageJob> {
    let job = body["jobs"].as_array()?.iter().find(|j| j["name"] == job_name)?;
    Some(PackageJob {
        status: job["status"].as_str()?.to_string(),
        started_at: ts(&job["started_at"]),
        step: job["steps"].as_array()
            .and_then(|steps| steps.iter().find(|s| s["status"] == "in_progress"))
            .and_then(|step| step["name"].as_str())
            .map(str::to_string),
    })
}

fn apply_platform(status: &mut BuildStatus, cache: &Cache, platform: &'static str) {
    status.platform = Some(platform);
    // A workflow-level average includes other platforms and publication.
    status.typical_secs = None;
    status.building.retain_mut(|run| {
        let job = cache.jobs.get(&run.key())
            .and_then(|details| details.package.as_ref());
        match job {
            Some(job) if job.status == "completed" => false,
            Some(job) if job.status == "in_progress" => {
                run.status = job.status.clone();
                run.started_at = job.started_at;
                run.step = job.step.clone();
                true
            }
            _ => {
                if run.status == "in_progress" {
                    run.status = "queued".into();
                }
                run.started_at = 0;
                true
            }
        }
    });
}

pub(crate) fn reset_backoff() {
    let mut cache = CACHE.lock().unwrap();
    cache.not_before = 0;
    cache.etag = None;
    cache.jobs.clear();
}

/// The release builds GitHub knows about, refreshed at most once a minute.
pub async fn status(http: &Http, current: &str, testing: bool) -> BuildStatus {
    let endpoint = format!("https://api.github.com/repos/{REPO}");
    status_at(http, current, testing, &CACHE, crate::db::now(), &endpoint).await
}

async fn status_at(
    http: &Http,
    current: &str,
    testing: bool,
    cache: &Mutex<Cache>,
    now: i64,
    endpoint: &str,
) -> BuildStatus {
    let major_minor = current.rsplit_once('.').map(|(a, _)| a).unwrap_or("0.1");
    let native = platform().filter(|_| http.has_github_token());
    let (etag, wait) = {
        let mut c = cache.lock().unwrap();
        if c.testing != testing {
            // The channel changed: a different list.
            c.testing = testing;
            c.etag = None;
            c.runs.clear();
            c.jobs.clear();
            c.not_before = 0;
        }
        let wait = c.not_before > now || http.network.is_paused();
        if !wait {
            c.not_before = now + 55;
        }
        (c.etag.clone(), wait)
    };
    let mut error = None;
    if !wait {
        let filter = if testing { "event=push&per_page=20" } else { "branch=main&per_page=12" };
        let runs_url = format!("{endpoint}/actions/workflows/build.yml/runs?{filter}");
        let can_check_jobs = match fetch(http, etag.as_deref(), &runs_url, now).await {
            Ok(Fetched::Changed { body, etag, low_quota_reset }) => {
                let mut c = cache.lock().unwrap();
                c.runs = parse_runs(&body, major_minor, testing);
                let Cache { jobs, runs, .. } = &mut *c;
                jobs.retain(|key, _| runs.iter().any(|r| r.key() == *key && r.status != "completed"));
                c.etag = etag;
                c.not_before = c.not_before.max(low_quota_reset.unwrap_or_default());
                low_quota_reset.is_none()
            }
            Ok(Fetched::Same { low_quota_reset }) => {
                let mut c = cache.lock().unwrap();
                c.not_before = c.not_before.max(low_quota_reset.unwrap_or_default());
                low_quota_reset.is_none()
            }
            Ok(Fetched::Limited(until)) => {
                cache.lock().unwrap().not_before = until;
                error = Some("GitHub is limiting requests for now".to_string());
                false
            }
            Err(e) => {
                cache.lock().unwrap().not_before = now + 120;
                error = Some(e.to_string());
                false
            }
        };
        if let Some((_, job_name)) = native.filter(|_| can_check_jobs) {
            error = refresh_package(http, current, cache, now, endpoint, job_name).await;
        }
    }
    let c = cache.lock().unwrap();
    let mut result = summarize(&c.runs, current);
    if let Some((platform, _)) = native {
        apply_platform(&mut result, &c, platform);
    }
    result.error = error;
    result
}

async fn refresh_package(
    http: &Http,
    current: &str,
    cache: &Mutex<Cache>,
    now: i64,
    endpoint: &str,
    job_name: &str,
) -> Option<String> {
    let (key, etag) = {
        let c = cache.lock().unwrap();
        let mine = build_number(current);
        // Follow the oldest eligible workflow until this OS is done, not
        // until other platforms finish. One extra authenticated GET per poll.
        let Some(run) = c.runs.iter()
            .filter(|r| r.id != 0 && r.number > mine && r.status == "in_progress")
            .filter(|r| !c.jobs.get(&r.key())
                .and_then(|d| d.package.as_ref()).is_some_and(|j| j.status == "completed"))
            .min_by_key(|r| r.number) else { return None };
        let key = run.key();
        let etag = c.jobs.get(&key).and_then(|d| d.etag.clone());
        (key, etag)
    };
    if !http.has_github_token() || http.network.is_paused() {
        return None;
    }
    let (id, attempt) = key;
    let url = format!("{endpoint}/actions/runs/{id}/attempts/{attempt}/jobs?per_page=30");
    match fetch(http, etag.as_deref(), &url, now).await {
        Ok(Fetched::Changed { body, etag, low_quota_reset }) => {
            let mut c = cache.lock().unwrap();
            c.not_before = c.not_before.max(low_quota_reset.unwrap_or_default());
            c.jobs.insert(key, JobDetails {
                etag,
                package: package_job(&body, job_name),
            });
            None
        }
        Ok(Fetched::Same { low_quota_reset }) => {
            let mut c = cache.lock().unwrap();
            c.not_before = c.not_before.max(low_quota_reset.unwrap_or_default());
            None
        }
        Ok(Fetched::Limited(until)) => {
            cache.lock().unwrap().not_before = until;
            Some("GitHub is limiting requests for now".into())
        }
        Err(e) => {
            cache.lock().unwrap().not_before = now + 120;
            Some(e.to_string())
        }
    }
}

enum Fetched {
    Changed {
        body: Value,
        etag: Option<String>,
        low_quota_reset: Option<i64>,
    },
    Same { low_quota_reset: Option<i64> },
    /// Rate-limited until this time (unix seconds).
    Limited(i64),
}

async fn fetch(http: &Http, etag: Option<&str>, url: &str, now: i64) -> Result<Fetched> {
    let mut req = http.github_metadata(url);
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
    let retry_after = header("retry-after").and_then(|s| s.parse::<i64>().ok());
    if status == 401 {
        return Err(Error::other("GitHub rejected the token. Replace or clear it in Account settings."));
    }
    if status == 429 || (status == 403 &&
        (!http.has_github_token() || header("x-ratelimit-remaining").as_deref() == Some("0") || retry_after.is_some()))
    {
        let reset = retry_after.map(|s| now.saturating_add(s.max(1)))
            .or_else(|| header("x-ratelimit-reset").and_then(|s| s.parse::<i64>().ok()).filter(|&s| s > now))
            .unwrap_or(now + 600);
        return Ok(Fetched::Limited(reset));
    }
    // A few requests left this hour: slow down until the reset.
    let low = header("x-ratelimit-remaining")
        .and_then(|s| s.parse::<i64>().ok())
        .is_some_and(|n| n < 5);
    let low_quota_reset = if low {
        header("x-ratelimit-reset").and_then(|s| s.parse::<i64>().ok())
    } else {
        None
    };
    if status == 304 {
        return Ok(Fetched::Same { low_quota_reset });
    }
    if !(200..300).contains(&status) {
        return Err(Error::other(format!("GitHub answered {status}")));
    }
    let etag = header("etag");
    Ok(Fetched::Changed { body: resp.json().await?, etag, low_quota_reset })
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
            step: None,
            id: number,
            attempt: 1,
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

    // Use the real HTTP decoder and polling path, without spending GitHub quota.
    async fn poll(
        http: &Http,
        cache: &Mutex<Cache>,
        now: i64,
        testing: bool,
        reply: &str,
        etag: Option<&str>,
    ) -> BuildStatus {
        let filter = if testing { "event=push&per_page=20" } else { "branch=main&per_page=12" };
        let path = format!("/actions/workflows/build.yml/runs?{filter}");
        poll_responses(http, cache, now, testing, &[(&path, etag, reply)]).await
    }

    async fn poll_responses(
        http: &Http,
        cache: &Mutex<Cache>,
        now: i64,
        testing: bool,
        responses: &[(&str, Option<&str>, &str)],
    ) -> BuildStatus {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = async {
            for (path, etag, reply) in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = String::new();
                let mut reader = tokio::io::BufReader::new(&mut stream);
                let mut line = String::new();
                loop {
                    assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    request.push_str(&line);
                    line.clear();
                }
                assert!(request.starts_with(&format!("GET {path} ")), "{request}");
                let request = request.to_ascii_lowercase();
                assert_eq!(
                    request.lines().find_map(|l| l.strip_prefix("if-none-match: ")),
                    *etag,
                );
                assert!(!request.contains("authorization:"));
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        };
        let (_, result) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(server, status_at(http, "0.2.1", testing, cache, now, &endpoint))
        }).await.expect("local GitHub polling fixture timed out");
        result
    }

    fn github_reply(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        )
    }

    #[tokio::test]
    async fn github_poll_respects_quota_etag_pause_and_channel() {
        const NOW: i64 = 1_000;
        const RESET: i64 = 2_000;
        const NO_SERVER: &str = "http://127.0.0.1:0/runs";
        let dir = tempfile::tempdir().unwrap();
        let http = Http::new(crate::db::Db::open(&dir.path().join("test.db")).unwrap()).unwrap();
        let cache = Mutex::new(Cache::default());
        let body = r#"{"workflow_runs":[{"event":"push","head_branch":"main","run_number":2,"status":"in_progress"}]}"#;
        let ordinary = github_reply("200 OK", "ETag: \"first\"\r\nx-ratelimit-remaining: 20\r\nx-ratelimit-reset: 2000\r\n", body);
        let result = poll(&http, &cache, NOW, false, &ordinary, None).await;
        assert_eq!(result.building[0].number, 2);
        assert_eq!(cache.lock().unwrap().not_before, NOW + 55);

        let unchanged = github_reply("304 Not Modified", "", "");
        let result = poll(&http, &cache, NOW + 55, false, &unchanged, Some("\"first\"")).await;
        assert_eq!(result.building[0].number, 2);
        assert_eq!(cache.lock().unwrap().not_before, NOW + 110);

        let low = github_reply("200 OK", "ETag: \"near\"\r\nx-ratelimit-remaining: 4\r\nx-ratelimit-reset: 2000\r\n", body);
        poll(&http, &cache, NOW + 110, false, &low, Some("\"first\"")).await;
        assert_eq!(cache.lock().unwrap().not_before, RESET);
        let result = status_at(&http, "0.2.1", false, &cache, RESET - 1, NO_SERVER).await;
        assert_eq!(result.building[0].number, 2);
        assert!(result.error.is_none());

        let missing = github_reply("200 OK", "x-ratelimit-remaining: 4\r\n", body);
        let result = poll(&http, &cache, RESET - 1, true, &missing, None).await;
        assert_eq!(result.building[0].number, 2);
        assert_eq!(cache.lock().unwrap().not_before, RESET + 54);

        http.network.set_paused(true);
        let result = status_at(&http, "0.2.1", true, &cache, RESET + 54, NO_SERVER).await;
        assert!(result.error.is_none());
        assert_eq!(cache.lock().unwrap().not_before, RESET + 54);
    }

    #[tokio::test]
    async fn tracks_only_native_package_and_keeps_signed_check_hint() {
        let dir = tempfile::tempdir().unwrap();
        let http = Http::new(crate::db::Db::open(&dir.path().join("test.db")).unwrap()).unwrap();
        http.set_github_fixture_token(Some("fixture_only")).unwrap();
        let cache = Mutex::new(Cache::default());
        let (os, package_name) = platform().unwrap();
        let runs_path = "/actions/workflows/build.yml/runs?branch=main&per_page=12";
        let jobs_path = "/actions/runs/123/attempts/2/jobs?per_page=30";
        let runs = github_reply("200 OK", "ETag: \"runs\"\r\n", r#"{"workflow_runs":[{"id":123,"run_attempt":2,"event":"push","head_branch":"main","run_number":2,"status":"in_progress"}]}"#);
        let running_job = serde_json::json!({"jobs": [
            {"name": "Publish release", "status": "in_progress"},
            {"name": package_name, "status": "in_progress", "started_at": "1970-01-01T00:01:30Z", "steps": [
                {"status": "completed", "name": "Checkout"}, {"status": "in_progress", "name": "Package app"}
            ]},
        ]});
        let jobs = github_reply("200 OK", "ETag: \"jobs\"\r\n", &running_job.to_string());
        let first = poll_responses(&http, &cache, 100, false, &[
            (runs_path, None, &runs), (jobs_path, None, &jobs),
        ]).await;
        assert_eq!(first.platform, Some(os));
        assert_eq!(first.building[0].started_at, 90);
        assert_eq!(first.building[0].step.as_deref(), Some("Package app"));
        assert_eq!(first.typical_secs, None);

        let waiting = status_at(&http, "0.2.1", false, &cache, 154, "http://127.0.0.1:0").await;
        assert_eq!(waiting.building[0].step.as_deref(), Some("Package app"));
        let unchanged = github_reply("304 Not Modified", "", "");
        let completed_job = serde_json::json!({"jobs": [
            {"name": package_name, "status": "completed"},
            {"name": "Add macOS to release", "status": "in_progress"}
        ]});
        let jobs = github_reply("200 OK", "", &completed_job.to_string());
        let done = poll_responses(&http, &cache, 155, false, &[
            (runs_path, Some("\"runs\""), &unchanged), (jobs_path, Some("\"jobs\""), &jobs),
        ]).await;
        assert!(done.building.is_empty());
        assert!(done.published.is_empty());
        assert_eq!(done.release_check_number, Some(2));
        let still_done = poll_responses(&http, &cache, 210, false, &[
            (runs_path, Some("\"runs\""), &unchanged),
        ]).await;
        assert!(still_done.building.is_empty());
        assert_eq!(still_done.release_check_number, Some(2));

        http.set_github_fixture_token(None).unwrap();
        let anonymous = poll_responses(&http, &cache, 265, false, &[
            (runs_path, Some("\"runs\""), &unchanged),
        ]).await;
        assert_eq!(anonymous.platform, None);
        assert_eq!(anonymous.building[0].status, "in_progress");
    }

    #[tokio::test]
    async fn github_throttling_uses_reset_or_ten_minute_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let http = Http::new(crate::db::Db::open(&dir.path().join("test.db")).unwrap()).unwrap();
        for status in ["403 Forbidden", "429 Too Many Requests"] {
            let cache = Mutex::new(Cache::default());
            let now = crate::db::now();
            let reset = now + 300;
            let reply = github_reply(status, &format!("x-ratelimit-reset: {reset}\r\n"), "");
            let result = poll(&http, &cache, now, false, &reply, None).await;
            assert!(result.error.unwrap().contains("GitHub is limiting requests"));
            assert_eq!(cache.lock().unwrap().not_before, reset);

            let reply = github_reply(status, "", "");
            let result = poll(&http, &cache, reset, false, &reply, None).await;
            assert!(result.error.is_some());
            let until = cache.lock().unwrap().not_before;
            assert_eq!(until, reset + 600);
        }
    }
}
