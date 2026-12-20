//! Release builds in progress on GitHub Actions, so the app can show that a
//! new version is on its way (and install it as soon as it's published).
//!
//! The runs list is fetched at most once a minute with the ETag of the last
//! answer. GitHub does not count authenticated 304 responses toward the
//! primary rate limit.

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

#[derive(Default)]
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

pub(crate) fn reset_backoff() {
    let mut cache = CACHE.lock().unwrap();
    cache.not_before = 0;
    cache.etag = None;
}

/// The release builds GitHub knows about, refreshed at most once a minute.
pub async fn status(http: &Http, current: &str, testing: bool) -> BuildStatus {
    let endpoint = format!("https://api.github.com/repos/{REPO}/actions/workflows/build.yml/runs");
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
    let (etag, wait) = {
        let mut c = cache.lock().unwrap();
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
        match fetch(http, etag.as_deref(), testing, endpoint).await {
            Ok(Fetched::Changed { runs, etag, low_quota_reset }) => {
                let mut c = cache.lock().unwrap();
                c.runs = parse_runs(&runs, major_minor, testing);
                c.etag = etag;
                c.not_before = (now + 55).max(low_quota_reset.unwrap_or_default());
            }
            Ok(Fetched::Same) => cache.lock().unwrap().not_before = now + 55,
            Ok(Fetched::Limited(until)) => {
                cache.lock().unwrap().not_before = until;
                error = Some("GitHub is limiting requests for now".to_string());
            }
            Err(e) => {
                cache.lock().unwrap().not_before = now + 120;
                error = Some(e.to_string());
            }
        }
    }
    let runs = cache.lock().unwrap().runs.clone();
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

async fn fetch(http: &Http, etag: Option<&str>, testing: bool, endpoint: &str) -> Result<Fetched> {
    let filter = if testing { "event=push&per_page=20" } else { "branch=main&per_page=12" };
    let mut req = http.github_metadata(&format!("{endpoint}?{filter}"));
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
    let retry_after = header("retry-after").and_then(|s| s.parse::<i64>().ok());
    if status == 401 {
        return Err(Error::other("GitHub rejected the token. Replace or clear it in Updates & log."));
    }
    if status == 429 || (status == 403 &&
        (!http.has_github_token() || header("x-ratelimit-remaining").as_deref() == Some("0") || retry_after.is_some()))
    {
        let now = crate::db::now();
        let reset = retry_after.map(|s| now.saturating_add(s.max(1)))
            .or_else(|| header("x-ratelimit-reset").and_then(|s| s.parse::<i64>().ok()).filter(|&s| s > now))
            .unwrap_or(now + 600);
        return Ok(Fetched::Limited(reset));
    }
    if !(200..300).contains(&status) {
        return Err(Error::other(format!("GitHub answered {status}")));
    }
    let etag = header("etag");
    // A few requests left this hour: slow down until the reset.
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

    // Use the real HTTP decoder and polling path, without spending GitHub quota.
    async fn poll(
        http: &Http,
        cache: &Mutex<Cache>,
        now: i64,
        testing: bool,
        reply: &str,
        etag: Option<&str>,
    ) -> BuildStatus {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/runs", listener.local_addr().unwrap());
        let server = async {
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
            let filter = if testing { "event=push&per_page=20" } else { "branch=main&per_page=12" };
            assert!(request.starts_with(&format!("GET /runs?{filter} ")));
            let request = request.to_ascii_lowercase();
            assert_eq!(
                request.lines().find_map(|l| l.strip_prefix("if-none-match: ")),
                etag,
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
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
            let before = crate::db::now();
            let result = poll(&http, &cache, reset, false, &reply, None).await;
            assert!(result.error.is_some());
            let until = cache.lock().unwrap().not_before;
            assert!((before + 600..=crate::db::now() + 600).contains(&until));
        }
    }
}
