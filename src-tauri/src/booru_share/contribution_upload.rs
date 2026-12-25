//! Maintainer-only submission of a verified one-site staging bundle.
use std::{collections::HashSet, path::Path, time::Duration};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use reqwest::{header, Method, Response, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use crate::error::{Error, Result};

pub(super) const STALE_BASE: &str = "The published cache changed. Sync and prepare this contribution again.";
pub(super) const STALE_TIP: &str = "Cache main changed during upload. Retry with the same proposal to recheck its base.";

const REPO: &str = "The-Nautilus-Society/Argonaut-Cache";
const OWNER: &str = "The-Nautilus-Society";
pub(super) const API: &str = "https://api.github.com/repos/The-Nautilus-Society/Argonaut-Cache";
const WEB: &str = "https://github.com/The-Nautilus-Society/Argonaut-Cache/pull/";
const RUNS_PATH: &str = "actions/workflows/validate-contribution.yml/runs?event=workflow_dispatch&branch=main&per_page=100";
const META_MAX: usize = 8 * 1024 * 1024;
const PROPOSAL_MAX: usize = 64 * 1024;
const SHARD_MAX: usize = 48_000_000;
const TOTAL_MAX: usize = 512 * 1024 * 1024;
const MAX_FILES: usize = 120;
const MAGIC: [u8; 6] = [0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c];

use super::Proposal;

fn err(message: impl Into<String>) -> Error {
    Error::other(message.into())
}

pub(super) fn hex_id(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn id(value: &Value, key: &str) -> Result<String> {
    value[key].as_str().filter(|x| hex_id(x, 40)).map(str::to_owned)
        .ok_or_else(|| err("GitHub returned an invalid cache repository object ID"))
}

pub(super) fn hash(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub(super) fn archive_digest<'a>(name: &'a str, site: &str) -> Option<&'a str> {
    let rest = name.strip_prefix("v2-")?.strip_prefix(site)?.strip_prefix('-')?;
    rest.strip_suffix(".7z").filter(|x| hex_id(x, 64))
}

async fn file(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let meta = tokio::fs::symlink_metadata(path).await?;
    if !meta.file_type().is_file() || meta.len() > limit as u64 {
        return Err(err("Proposal has a missing, non-regular or oversized file"));
    }
    let opened = tokio::fs::File::open(path).await?;
    if !opened.metadata().await?.is_file() {
        return Err(err("Proposal files must be regular files"));
    }
    let mut data = Vec::with_capacity(meta.len() as usize);
    opened.take(limit as u64 + 1).read_to_end(&mut data).await?;
    if data.len() > limit {
        return Err(err("Proposal file grew beyond its size limit"));
    }
    Ok(data)
}

async fn archive(dir: &Path, p: &Proposal, name: &str) -> Result<Vec<u8>> {
    let digest = archive_digest(name, &p.site)
        .ok_or_else(|| err("Proposal includes an invalid archive name"))?;
    let bytes = file(&dir.join(name), SHARD_MAX).await?;
    if !bytes.starts_with(&MAGIC) || hash(&bytes) != digest {
        return Err(err("Proposal archive format or SHA-256 does not match"));
    }
    Ok(bytes)
}

async fn preflight(dir: &Path, expected_proposal: &[u8]) -> Result<(Vec<u8>, Proposal)> {
    if !tokio::fs::symlink_metadata(dir).await?.file_type().is_dir() {
        return Err(err("Proposal staging directory is not a regular directory"));
    }
    let raw = file(&dir.join("proposal.json"), PROPOSAL_MAX).await?;
    if raw != expected_proposal {
        return Err(err("The staged proposal changed after review. Prepare it again."));
    }
    let p: Proposal = serde_json::from_slice(&raw)
        .map_err(|_| err("Invalid contribution proposal JSON"))?;
    if p.site.is_empty() || p.site.len() > 64
        || !p.site.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || !p.site.as_bytes()[0].is_ascii_alphanumeric()
        || dir.file_name().and_then(|n| n.to_str()) != Some(p.site.as_str())
        || !hex_id(&p.base_manifest_sha256, 64)
        || p.base_site_sha256.as_ref().is_some_and(|d| !hex_id(d, 64))
        || p.archives.is_empty() || p.archives.len() > MAX_FILES || p.replace.len() > MAX_FILES
    {
        return Err(err("Invalid contribution site, base manifest or archive count"));
    }
    let mut files = HashSet::new();
    if p.archives.iter().chain(&p.replace)
        .any(|n| archive_digest(n, &p.site).is_none() || !files.insert(n.as_str()))
    {
        return Err(err("Proposal includes an invalid, repeated or overlapping archive name"));
    }
    let expected: HashSet<_> = p.archives.iter().map(String::as_str)
        .chain(std::iter::once("proposal.json")).collect();
    let mut seen = HashSet::new();
    let mut entries = tokio::fs::read_dir(dir).await?;
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name().into_string().map_err(|_| err("Invalid staging filename"))?;
        if !expected.contains(name.as_str()) || !entry.file_type().await?.is_file() {
            return Err(err("Unexpected file in the contribution directory"));
        }
        seen.insert(name);
    }
    if seen.len() != expected.len() {
        return Err(err("A staged contribution file is missing"));
    }
    let mut size = 0;
    for name in &p.archives {
        size += archive(dir, &p, name).await?.len();
        if size > TOTAL_MAX {
            return Err(err("Contribution is over the 512 MiB direct-upload limit"));
        }
    }
    Ok((raw, p))
}

pub(super) struct GitHub {
    client: reqwest::Client,
    origin: String,
    auth: header::HeaderValue,
    delay: Duration,
}

impl GitHub {
    pub(super) fn new(origin: &str, token: &str, delay: Duration, builder: reqwest::ClientBuilder) -> Result<Self> {
        if token.is_empty() || token.bytes().any(|b| b.is_ascii_whitespace()) {
            return Err(err("The cache upload token is missing or invalid"));
        }
        let mut auth = header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| err("Invalid cache upload credential"))?;
        auth.set_sensitive(true);
        let client = builder.redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15)).timeout(Duration::from_secs(300))
            .user_agent("ArgonautCacheContributions")
            .build().map_err(|_| err("Could not initialize GitHub cache upload"))?;
        Ok(Self { client, origin: origin.to_owned(), auth, delay })
    }

    pub(super) async fn send(&self, method: Method, path: &str, accept: &str, body: Option<Value>) -> Result<Response> {
        let write = method == Method::POST;
        let read_runs = method == Method::GET && path == RUNS_PATH;
        // Reads and content-addressed Git objects can be repeated after a lost
        // response. Ref/PR/dispatch writes must use the existing receipt recovery.
        let retryable = method == Method::GET || (write && matches!(path, "git/blobs" | "git/trees"));
        let operation = path.split('?').next().unwrap_or(path);
        let mut req = self.client.request(method, format!("{}/{path}", self.origin))
            .header(header::ACCEPT, accept)
            .header("X-GitHub-Api-Version", "2022-11-28");
        // Pin the public publication anonymously; the dedicated write token
        // is for repo operations only and is never sent to the raw CDN.
        if !path.starts_with("contents/booru-cache/manifest-v2.json?ref=")
            && !read_runs {
            req = req.header(header::AUTHORIZATION, self.auth.clone());
        }
        if let Some(body) = body {
            req = req.json(&body);
        }
        for attempt in 0..=2 {
            if write {
                tokio::time::sleep(self.delay).await;
            }
            let response = req.try_clone().ok_or_else(|| err("Could not repeat GitHub cache request"))?.send().await;
            let transient = match &response {
                Ok(reply) => matches!(reply.status(),
                    StatusCode::INTERNAL_SERVER_ERROR | StatusCode::BAD_GATEWAY
                    | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT),
                Err(error) => error.is_connect() || error.is_timeout() || error.is_request(),
            };
            if !retryable || !transient || attempt == 2 {
                return response.map_err(|_| err(format!("GitHub cache request ({operation}) did not complete. Retry with this same proposal.")));
            }
            // Never retry access denied or rate-limit responses. A repeated
            // object write returns the same Git object without creating a PR.
            log::info!("Transient GitHub cache request failure ({operation}); retrying ({}/2).", attempt + 1);
            tokio::time::sleep(self.delay.saturating_mul(3 << (attempt * 2))).await;
        }
        unreachable!()
    }

    async fn bytes(&self, response: Response) -> Result<Vec<u8>> {
        self.bytes_limited(response, META_MAX).await
    }

    pub(super) async fn bytes_limited(&self, response: Response, limit: usize) -> Result<Vec<u8>> {
        let status = response.status();
        if matches!(status, StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS) {
            return Err(err("GitHub denied or rate-limited cache upload. Check access and wait before retrying."));
        }
        if !status.is_success() {
            let operation = response.url().path().strip_prefix("/repos/The-Nautilus-Society/Argonaut-Cache/").unwrap_or(response.url().path());
            return Err(err(format!("GitHub cache request failed ({operation}, HTTP {}). Retry with this same proposal.", status.as_u16())));
        }
        let mut response = response;
        let mut result = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| err("Incomplete GitHub cache response"))? {
            if result.len() + chunk.len() > limit {
                return Err(err("GitHub cache response exceeded the size limit"));
            }
            result.extend_from_slice(&chunk);
        }
        Ok(result)
    }

    pub(super) async fn request(&self, method: Method, path: &str, body: Option<Value>) -> Result<Option<Value>> {
        let res = self.send(method.clone(), path, "application/vnd.github+json", body).await?;
        if method == Method::GET && res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let data = self.bytes(res).await?;
        serde_json::from_slice(&data).map(Some).map_err(|_| err("GitHub cache response was invalid"))
    }

    pub(super) async fn get(&self, path: &str) -> Result<Value> {
        self.request(Method::GET, path, None).await?
            .ok_or_else(|| err("Could not read the cache repository with this token"))
    }

    pub(super) async fn post(&self, path: &str, value: Value) -> Result<Value> {
        self.request(Method::POST, path, Some(value)).await?
            .ok_or_else(|| err("GitHub did not accept the cache proposal"))
    }

    pub(super) async fn tip(&self) -> Result<String> {
        id(&self.get("git/ref/heads/main").await?["object"], "sha")
    }

    async fn publication(&self, revision: &str, p: &Proposal) -> Result<()> {
        // Use the public GitHub API's raw representation. The pilot requires
        // anonymous manifest access, even if this maintainer has a write token.
        let path = format!("contents/booru-cache/manifest-v2.json?ref={revision}");
        let response = self.send(Method::GET, &path, "application/vnd.github.raw+json", None).await?;
        let raw = self.bytes(response).await?;
        if p.base_site_sha256.is_none() && hash(&raw) != p.base_manifest_sha256 {
            return Err(err(STALE_BASE));
        }
        let manifest: Value = serde_json::from_slice(&raw).map_err(|_| err("Published cache manifest was invalid"))?;
        if manifest["format"] != "stashddl-booru-cache" || manifest["version"] != 2 {
            return Err(err("The published cache is not V2"));
        }
        let pack = manifest["packs"].as_array().and_then(|packs| packs.iter()
            .find(|x| x["booru"].as_str() == Some(p.site.as_str())))
            .and_then(|x| x["files"].as_array()).ok_or_else(|| err("This site is not published for the direct-upload pilot"))?;
        let names: HashSet<_> = pack.iter().filter_map(|x| x["file"].as_str()).collect();
        let compatible = match &p.base_site_sha256 {
            Some(expected) => names.len() == pack.len()
                && super::archive_set_digest(names.iter().copied()) == *expected,
            None => hash(&raw) == p.base_manifest_sha256,
        };
        if !compatible {
            return Err(err(STALE_BASE));
        }
        if p.replace.iter().any(|n| !names.contains(n.as_str()))
            || p.archives.iter().any(|n| names.contains(n.as_str()))
            || names.len() - p.replace.len() + p.archives.len() > MAX_FILES
        {
            return Err(err("Proposal does not match the published archive list"));
        }
        Ok(())
    }

    pub(super) async fn notify_dispatcher(&self, url: &str) {
        // A valid draft is already durable. Failure to signal the optional
        // event must not lose its receipt; scheduled dispatch is the fallback.
        let number = url.rsplit('/').next().and_then(|value| value.parse::<u64>().ok());
        let result = tokio::time::timeout(Duration::from_secs(15),
            self.send(Method::POST, "dispatches", "application/vnd.github+json",
                Some(json!({"event_type":"cache-contribution-ready","client_payload":{"pull_request":number}})))).await;
        if !result.is_ok_and(|reply| reply.is_ok_and(|reply| reply.status() == StatusCode::NO_CONTENT)) {
            log::info!("Cache draft was created; scheduled dispatcher will pick it up.");
        }
    }

    async fn prior_pr(&self, branch: &str, sha: &str) -> Result<Option<String>> {
        let path = format!("pulls?state=all&base=main&head={OWNER}%3A{branch}&per_page=10");
        let pulls = self.get(&path).await?;
        let rows = pulls.as_array().ok_or_else(|| err("GitHub returned an invalid proposal list"))?;
        if rows.is_empty() {
            return Ok(None);
        }
        if rows.len() != 1 || rows[0]["state"] != "open" {
            return Err(err("This proposal already has a pull request. Check the repository before resubmitting."));
        }
        pr_url(&rows[0], branch, sha).map(Some)
    }

    pub(super) async fn blob(&self, bytes: Vec<u8>) -> Result<String> {
        let body = STANDARD.encode(&bytes);
        drop(bytes);
        id(&self.post("git/blobs", json!({"encoding":"base64","content":body})).await?, "sha")
    }
}

fn pr_url(p: &Value, branch: &str, sha: &str) -> Result<String> {
    let number = p["number"].as_u64().filter(|n| *n != 0)
        .ok_or_else(|| err("GitHub returned an invalid pull request number"))?;
    let url = format!("{WEB}{number}");
    if p["html_url"].as_str() != Some(url.as_str()) || p["head"]["sha"] != sha
        || p["head"]["ref"] != branch || p["head"]["repo"]["full_name"] != REPO
        || p["base"]["ref"] != "main" || p["base"]["repo"]["full_name"] != REPO
        || p["draft"] != true
    {
        return Err(err("GitHub did not confirm the expected draft proposal"));
    }
    Ok(url)
}

fn staging_names(value: &Value) -> Result<HashSet<&str>> {
    let entries = value.as_array().ok_or_else(|| err("Invalid cache staging directory listing"))?;
    let mut names = HashSet::new();
    for entry in entries {
        let name = entry["name"].as_str().ok_or_else(|| err("Invalid cache staging path"))?;
        if entry["type"] != "file" || !names.insert(name) {
            return Err(err("Invalid cache staging directory entry"));
        }
    }
    Ok(names)
}

async fn submit_with(git: &GitHub, dir: &Path, raw: Vec<u8>, p: &Proposal, job: Option<&crate::activity::Running>) -> Result<String> {
    let digest = hash(&raw);
    let branch = format!("cache-proposal/{}/{digest}", p.site);
    let commit_message = format!("Argonaut cache proposal: {} ({digest})", p.site);
    let ref_path = format!("git/ref/heads/{branch}");
    let main = git.tip().await?;
    git.publication(&main, p).await?;

    let sha = if let Some(existing) = git.request(Method::GET, &ref_path, None).await? {
        let sha = id(&existing["object"], "sha")?;
        let commit = git.get(&format!("git/commits/{sha}")).await?;
        let parents = commit["parents"].as_array().filter(|a| a.len() == 1)
            .ok_or_else(|| err("An existing proposal branch could not be verified"))?;
        let base = id(&parents[0], "sha")?;
        if commit["message"] != commit_message {
            return Err(err("An existing proposal branch could not be verified"));
        }
        if base != main {
            git.publication(&base, p).await?;
        }
        let path = format!("contents/submissions/{}/proposal.json?ref={sha}", p.site);
        let response = git.send(Method::GET, &path, "application/vnd.github.raw+json", None).await?;
        if git.bytes(response).await? != raw {
            return Err(err("An existing proposal branch could not be verified"));
        }
        let listing = git.get(&format!("contents/submissions/{}?ref={sha}", p.site)).await?;
        let mut names = staging_names(&listing)?;
        names.remove("README.md");
        if !names.remove("proposal.json") || names != p.archives.iter().map(String::as_str).collect() {
            return Err(err("An existing proposal branch has different staged files"));
        }
        sha
    } else {
        let existing_dir = format!("contents/submissions/{}?ref={main}", p.site);
        if let Some(value) = git.request(Method::GET, &existing_dir, None).await? {
            if staging_names(&value)? != HashSet::from(["README.md"]) {
                return Err(err("The published branch already contains a submission for this site. Ask a maintainer to clear it."));
            }
        }
        let main_commit = git.get(&format!("git/commits/{main}")).await?;
        let tree = id(&main_commit["tree"], "sha")?;
        let proposal_sha = git.blob(raw).await?;
        let mut entries = vec![json!({"path": format!("submissions/{}/proposal.json", p.site),
            "mode":"100644", "type":"blob", "sha":proposal_sha})];
        for (index, name) in p.archives.iter().enumerate() {
            let bytes = archive(dir, p, name).await?;
            if let Some(job) = job {
                job.detail(format!("Uploading archive {} of {} ({:.1} MiB)", index + 1, p.archives.len(), bytes.len() as f64 / 1_048_576.0));
                job.progress(index as u64, p.archives.len() as u64);
            }
            entries.push(json!({"path": format!("submissions/{}/{name}", p.site),
                "mode":"100644", "type":"blob", "sha":git.blob(bytes).await?}));
        }
        if let Some(job) = job {
            job.detail("Creating verified draft branch");
            job.progress(p.archives.len() as u64, p.archives.len() as u64);
        }
        let tree = id(&git.post("git/trees", json!({"base_tree":tree,"tree":entries})).await?, "sha")?;
        let identity = json!({"name":"Argonaut Cache Contributor","email":"argonaut-cache@users.noreply.github.com"});
        let sha = id(&git.post("git/commits", json!({"message":commit_message,"tree":tree,"parents":[main],
            "author":identity,"committer":identity})).await?, "sha")?;
        let latest = git.tip().await?;
        if latest != main {
            if p.base_site_sha256.is_none() {
                return Err(err(STALE_TIP));
            }
            git.publication(&latest, p).await?;
        }
        let reference = git.post("git/refs", json!({"ref":format!("refs/heads/{branch}"),"sha":sha})).await?;
        if id(&reference["object"], "sha")? != sha {
            return Err(err("GitHub did not confirm the expected proposal branch"));
        }
        sha
    };

    // A previous attempt can have created the PR even if its response was lost.
    if let Some(url) = git.prior_pr(&branch, &sha).await? {
        git.notify_dispatcher(&url).await;
        return Ok(url);
    }
    let latest = git.tip().await?;
    if latest != main {
        git.publication(&latest, p).await?;
    }
    let pr = git.post("pulls", json!({"title": format!("Cache contribution: {}", p.site),
        "body": "One-site Argonaut metadata contribution. This public draft stages the proposal only. The trusted repository workflow validates the exact proposal commit and may publish verified data after the checks pass. Do not merge the raw proposal branch.",
        "base":"main","head":branch,"draft":true,"maintainer_can_modify":false})).await?;
    let url = pr_url(&pr, &branch, &sha)?;
    git.notify_dispatcher(&url).await;
    Ok(url)
}

// Public Actions results need no additional contributor token permissions.
pub(super) async fn publish_runs(
    token: &str, builder: reqwest::ClientBuilder,
) -> Result<Vec<Value>> {
    let git = GitHub::new(API, token, Duration::from_secs(1), builder)?;
    git.get(RUNS_PATH).await?["workflow_runs"].as_array().cloned()
        .ok_or_else(|| err("Invalid cache validation run list"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DraftStatus {
    Open,
    Failed,
    Closed,
}

// A validator operates on main, so its head_sha is NOT the proposal's SHA.
// Only the exact publish run name identifies the PR revision it evaluated.
fn publish_failed(runs: &[Value], number: u64, head: &str) -> bool {
    let title = format!("Cache proposal #{number} @{head} (publish)");
    let mut matched = runs.iter().filter(|run| {
        run["display_title"].as_str() == Some(title.as_str())
            && run["head_branch"].as_str() == Some("main")
            && run["event"].as_str() == Some("workflow_dispatch")
    });
    let Some(first) = matched.next() else { return false; };
    let mut latest = first;
    if first["status"].as_str() != Some("completed") { return false; }
    for run in matched {
        if run["status"].as_str() != Some("completed") { return false; }
        if run["id"].as_u64() > latest["id"].as_u64() { latest = run; }
    }
    matches!(latest["conclusion"].as_str(),
        Some("failure" | "cancelled" | "timed_out" | "action_required" | "startup_failure"))
}

pub(super) async fn inspect_draft(
    token: &str, site: &str, digest: Option<&str>, url: Option<&str>, runs: &[Value], builder: reqwest::ClientBuilder,
) -> Result<Option<(DraftStatus, String)>> {
    let git = GitHub::new(API, token, Duration::from_secs(1), builder)?;
    let rows = if let Some(url) = url {
        let number = url.strip_prefix(WEB).and_then(|value| value.parse::<u64>().ok())
            .filter(|n| *n != 0).ok_or_else(|| err("Invalid cache draft receipt"))?;
        vec![git.get(&format!("pulls/{number}")).await?]
    } else if let Some(digest) = digest.filter(|value| hex_id(value, 64)) {
        let branch = format!("cache-proposal/{site}/{digest}");
        let value = git.get(&format!("pulls?state=all&base=main&head={OWNER}%3A{branch}&per_page=10")).await?;
        value.as_array().ok_or_else(|| err("Invalid cache draft list"))?.clone()
    } else {
        return Err(err("Previous cache submission has no recoverable draft reference"));
    };
    if rows.is_empty() {
        return Ok(None);
    }
    let pr = &rows[0];
    let number = pr["number"].as_u64().filter(|n| *n != 0)
        .ok_or_else(|| err("Invalid cache draft receipt"))?;
    let found_url = format!("{WEB}{number}");
    if rows.len() != 1 || pr["html_url"].as_str() != Some(found_url.as_str())
        || pr["base"]["ref"] != "main" || pr["base"]["repo"]["full_name"] != REPO
        || !pr["head"]["ref"].as_str().is_some_and(|r| {
            r.starts_with(&format!("cache-proposal/{site}/"))
                && digest.is_none_or(|d| r == format!("cache-proposal/{site}/{d}"))
        })
    {
        return Err(err("Could not verify cache draft identity"));
    }
    match pr["state"].as_str() {
        Some("closed") => Ok(Some((DraftStatus::Closed, found_url))),
        Some("open") => {
            // Recover the notification if the initial PR response was lost.
            // Existing confirmed drafts already have scheduled dispatch.
            if url.is_none() {
                git.notify_dispatcher(&found_url).await;
            }
            let head = id(&pr["head"], "sha")?;
            let status = if publish_failed(runs, number, &head) {
                DraftStatus::Failed
            } else {
                DraftStatus::Open
            };
            Ok(Some((status, found_url)))
        }
        _ => Err(err("Unknown cache draft state")),
    }
}

pub(super) struct SubmittedContribution {
    pub(super) url: String,
    pub(super) archives: Vec<(String, String)>,
}

pub(super) async fn submit(
    dir: &Path, token: &str, expected_proposal: &[u8], builder: reqwest::ClientBuilder,
) -> Result<SubmittedContribution> {
    let job = crate::activity::start("booru-contribution", "Sharing Booru cache");
    job.detail("Verifying prepared archives");
    let (raw, proposal) = preflight(dir, expected_proposal).await?;
    let github = GitHub::new(API, token, Duration::from_secs(1), builder)?;
    let url = submit_with(&github, dir, raw, &proposal, Some(&job)).await?;
    // Preflight rehashed every regular archive against its site-scoped name,
    // and submit_with confirmed the expected draft on that proposal commit.
    let archives = proposal.archives.iter().map(|name| {
        let sha = archive_digest(name, &proposal.site)
            .ok_or_else(|| err("Proposal includes an invalid archive name"))?;
        Ok((name.clone(), sha.to_owned()))
    }).collect::<Result<_>>()?;
    Ok(SubmittedContribution { url, archives })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    const MAIN: &str = "1111111111111111111111111111111111111111";
    const NEXT: &str = "2222222222222222222222222222222222222222";

    fn fixture() -> (tempfile::TempDir, std::path::PathBuf, Vec<u8>, Vec<u8>) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("example");
        std::fs::create_dir(&dir).unwrap();
        let published = serde_json::to_vec(&json!({
            "format":"stashddl-booru-cache","version":2,"packs":[{"booru":"example","files":[]}]
        })).unwrap();
        let name = format!("v2-example-{}.7z", hash(&MAGIC));
        std::fs::write(dir.join(&name), MAGIC).unwrap();
        let raw = serde_json::to_vec(&json!({"site":"example","baseManifestSha256":hash(&published),
            "archives":[name],"replace":[]})).unwrap();
        std::fs::write(dir.join("proposal.json"), &raw).unwrap();
        (root, dir, raw, published)
    }

    #[tokio::test]
    async fn preflight_binds_exact_user_review_and_archives() {
        let (_root, dir, raw, _) = fixture();
        let (_, p) = preflight(&dir, &raw).await.unwrap();
        assert!(preflight(&dir, b"different").await.is_err());
        std::fs::write(dir.join(&p.archives[0]), b"bad data").unwrap();
        assert!(preflight(&dir, &raw).await.is_err());
        std::fs::write(dir.join(&p.archives[0]), MAGIC).unwrap();
        std::fs::write(dir.join("argonaut.db"), []).unwrap();
        assert!(preflight(&dir, &raw).await.is_err());
    }

    #[derive(Clone, Copy)]
    enum Scenario { Draft, Stale, Race, Redirect, Retry }

    async fn run(scenario: Scenario) {
        let (_root, dir, raw, published) = fixture();
        let (_, p) = preflight(&dir, &raw).await.unwrap();
        let branch = format!("cache-proposal/{}/{}", p.site, hash(&raw));
        let branch_request = format!("git/ref/heads/{branch}");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let git = GitHub::new(&origin, "dummy-mock", Duration::ZERO, reqwest::Client::builder().no_proxy()).unwrap();
        let digest = hash(&raw);
        let staged = raw.clone();

        let server = tokio::spawn(async move {
            // Mock exact request sequence, without touching live GitHub.
            let n = match scenario {
                Scenario::Stale | Scenario::Redirect => 2,
                Scenario::Race => 10,
                Scenario::Draft => 15,
                Scenario::Retry => 8,
            };
            for index in 0..n {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let (end, len) = loop {
                    let mut buf = [0u8; 2048];
                    let read = socket.read(&mut buf).await.unwrap();
                    assert!(read != 0);
                    bytes.extend_from_slice(&buf[..read]);
                    if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let end = i + 4;
                        let headers = String::from_utf8_lossy(&bytes[..end]);
                        let len = headers.lines().find_map(|line| {
                            let (key, val) = line.split_once(':')?;
                            key.eq_ignore_ascii_case("content-length").then(|| val.trim().parse::<usize>().unwrap())
                        }).unwrap_or(0);
                        break (end, len);
                    }
                };
                while bytes.len() < end + len {
                    let mut buf = [0; 2048];
                    let read = socket.read(&mut buf).await.unwrap();
                    assert!(read != 0);
                    bytes.extend_from_slice(&buf[..read]);
                }
                let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
                let line = std::str::from_utf8(&bytes[..end]).unwrap().lines().next().unwrap();
                let mut parts = line.split_ascii_whitespace();
                let method = parts.next().unwrap();
                let path = parts.next().unwrap().trim_start_matches('/');
                assert_eq!(headers.contains("authorization: bearer dummy-mock"),
                    !path.starts_with("contents/booru-cache/manifest-v2.json?ref="));
                let body = || serde_json::from_slice::<Value>(&bytes[end..end + len]).unwrap();
                let mut state = "200 OK";
                let mut redirect = "";
                let response = match (method, path.split('?').next().unwrap()) {
                    ("GET", "git/ref/heads/main") => {
                        let sha = if matches!(scenario, Scenario::Race) && index == 9 { NEXT } else { MAIN };
                        json!({"object":{"sha":sha}}).to_string().into_bytes()
                    }
                    ("GET", "contents/booru-cache/manifest-v2.json") => {
                        assert!(path.ends_with(&format!("?ref={MAIN}")));
                        assert!(headers.contains("accept: application/vnd.github.raw+json"));
                        if matches!(scenario, Scenario::Redirect) {
                            state = "302 Found";
                            redirect = "Location: http://127.0.0.1:1/rejected\r\n";
                        }
                        if matches!(scenario, Scenario::Stale) { b"different".to_vec() } else { published.clone() }
                    }
                    ("GET", path) if path == branch_request => {
                        if matches!(scenario, Scenario::Retry) {
                            json!({"object":{"sha":NEXT}}).to_string().into_bytes()
                        } else {
                            state = "404 Not Found";
                            vec![]
                        }
                    }
                    ("GET", "contents/submissions/example") => {
                        let readme = json!({"name":"README.md", "type":"file"});
                        if path.ends_with(NEXT) {
                            let staged: Proposal = serde_json::from_slice(&raw).unwrap();
                            json!([readme, {"name":"proposal.json","type":"file"},
                                {"name":staged.archives[0],"type":"file"}]).to_string().into_bytes()
                        } else {
                            json!([readme]).to_string().into_bytes()
                        }
                    }
                    ("GET", "contents/submissions/example/proposal.json") => raw.clone(),
                    ("GET", path) if path == format!("git/commits/{MAIN}") =>
                        json!({"tree":{"sha":MAIN}}).to_string().into_bytes(),
                    ("GET", path) if path == format!("git/commits/{NEXT}") =>
                        json!({"parents":[{"sha":MAIN}],"message":format!("Argonaut cache proposal: example ({digest})")})
                            .to_string().into_bytes(),
                    ("POST", "git/blobs") => {
                        assert!(matches!(scenario, Scenario::Draft | Scenario::Race));
                        let b = body();
                        let got = STANDARD.decode(b["content"].as_str().unwrap()).unwrap();
                        assert!(got == raw || got == MAGIC);
                        json!({"sha":MAIN}).to_string().into_bytes()
                    }
                    ("POST", "git/trees") => {
                        let b = body();
                        assert_eq!(b["base_tree"], MAIN);
                        let entries = b["tree"].as_array().unwrap();
                        assert_eq!(entries.len(), 2);
                        assert!(entries.iter().all(|x| x["path"].as_str().unwrap().starts_with("submissions/example/")));
                        assert!(entries.iter().all(|x| x["mode"] == "100644"));
                        json!({"sha":MAIN}).to_string().into_bytes()
                    }
                    ("POST", "git/commits") => {
                        assert_eq!(body()["parents"], json!([MAIN]));
                        json!({"sha":NEXT}).to_string().into_bytes()
                    }
                    ("POST", "git/refs") => {
                        assert!(matches!(scenario, Scenario::Draft));
                        assert_eq!(body()["ref"], format!("refs/heads/{branch}"));
                        assert_eq!(body()["sha"], NEXT);
                        json!({"object":{"sha":NEXT}}).to_string().into_bytes()
                    }
                    ("GET" | "POST", "pulls") => {
                        let pr = json!({"number":42,"state":"open","draft":true,"html_url":format!("{WEB}42"),
                            "head":{"ref":branch,"sha":NEXT,"repo":{"full_name":REPO}},
                            "base":{"ref":"main","repo":{"full_name":REPO}}});
                        let response = if method == "POST" {
                            assert!(matches!(scenario, Scenario::Draft));
                            assert_eq!(body()["base"], "main");
                            assert_eq!(body()["head"], branch);
                            assert_eq!(body()["draft"], true);
                            let request = body();
                            let description = request["body"].as_str().unwrap();
                            assert!(description.contains("may publish verified data"));
                            assert!(description.contains("Do not merge the raw proposal branch."));
                            pr
                        } else if matches!(scenario, Scenario::Retry) {
                            json!([pr])
                        } else {
                            json!([])
                        };
                        response.to_string().into_bytes()
                    }
                    ("POST", "dispatches") => {
                        assert_eq!(body(), json!({"event_type":"cache-contribution-ready","client_payload":{"pull_request":42}}));
                        state = "204 No Content";
                        vec![]
                    }
                    _ => panic!("Unexpected request {method} {path} at step {index}"),
                };
                let head = format!("HTTP/1.1 {state}\r\nContent-Length: {}\r\n{redirect}Connection: close\r\n\r\n", response.len());
                socket.write_all(head.as_bytes()).await.unwrap();
                socket.write_all(&response).await.unwrap();
            }
        });
        let result = tokio::time::timeout(Duration::from_secs(10), submit_with(&git, &dir, staged, &p, None))
            .await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), server).await.unwrap().unwrap();
        match scenario {
            Scenario::Draft | Scenario::Retry => assert_eq!(result.unwrap(), format!("{WEB}42")),
            Scenario::Stale => assert!(result.unwrap_err().to_string().contains("published cache changed")),
            Scenario::Race => assert!(result.unwrap_err().to_string().contains("main changed")),
            Scenario::Redirect => assert!(result.unwrap_err().to_string().contains("HTTP 302")),
        }
    }

    #[tokio::test]
    async fn retries_only_safe_github_requests_and_never_repeats_pr_creation() {
        for (method, path, statuses) in [
            (Method::POST, "git/blobs", vec![502, 503, 200]),
            (Method::GET, "git/ref/heads/main", vec![500, 200]),
            (Method::POST, "pulls", vec![502]),
            (Method::POST, "git/refs", vec![502]),
            (Method::POST, "git/blobs", vec![401]),
            (Method::POST, "git/blobs", vec![429]),
            (Method::POST, "git/blobs", vec![502, 502, 502]),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let git = GitHub::new(&origin, "dummy-mock", Duration::ZERO,
                reqwest::Client::builder().no_proxy()).unwrap();
            let expected_method = method.clone();
            let expected = *statuses.last().unwrap();
            let server = tokio::spawn(async move {
                let mut original = None;
                for status in statuses {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut headers = Vec::new();
                    while !headers.ends_with(b"\r\n\r\n") {
                        headers.push(socket.read_u8().await.unwrap());
                    }
                    let headers = String::from_utf8(headers).unwrap().to_ascii_lowercase();
                    assert!(headers.starts_with(&format!("{} /{path} ", expected_method.as_str().to_ascii_lowercase())));
                    let len = headers.lines().find_map(|line| line.strip_prefix("content-length:")
                        .map(|n| n.trim().parse::<usize>().unwrap())).unwrap_or(0);
                    let mut body = vec![0; len];
                    socket.read_exact(&mut body).await.unwrap();
                    if let Some(previous) = &original {
                        assert_eq!(previous, &body, "A retry must send the identical object");
                    } else { original = Some(body); }
                    let reply = format!("HTTP/1.1 {status} Test\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
                    socket.write_all(reply.as_bytes()).await.unwrap();
                }
                assert!(tokio::time::timeout(Duration::from_millis(100), listener.accept()).await.is_err(),
                    "Unexpected additional request");
            });
            let body = (method == Method::POST).then(|| json!({"content":"dummy"}));
            let result = tokio::time::timeout(Duration::from_secs(5),
                git.send(method, path, "application/json", body)).await.unwrap().unwrap();
            assert_eq!(result.status().as_u16(), expected);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn github_draft_and_retry_are_data_only() {
        run(Scenario::Draft).await;
        run(Scenario::Retry).await;
    }

    #[tokio::test]
    async fn github_blocks_stale_base_changed_tip_and_redirect() {
        run(Scenario::Stale).await;
        run(Scenario::Race).await;
        run(Scenario::Redirect).await;
    }
}

#[cfg(test)]
mod validation_status_tests {
    use super::*;

    #[tokio::test]
    async fn validator_results_are_read_without_the_submission_token() {
        use tokio::{io::AsyncWriteExt, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with(&format!("GET /{RUNS_PATH} ")));
            assert!(!request.to_ascii_lowercase().contains("authorization:"));
            let body = r#"{"workflow_runs":[]}"#;
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        });
        let git = GitHub::new(&origin, "test-only-token", Duration::ZERO, reqwest::Client::builder().no_proxy()).unwrap();
        assert_eq!(git.get(RUNS_PATH).await.unwrap()["workflow_runs"], json!([]));
        server.await.unwrap();
    }

    #[test]
    fn only_failed_exact_publish_attempt_is_retryable() {
        let head = "a".repeat(40);
        let make = |number: u64, sha: &str, mode: &str, status: &str, conclusion: &str, id: u64| json!({
            "display_title": format!("Cache proposal #{number} @{sha} ({mode})"),
            "event": "workflow_dispatch", "head_branch": "main",
            "status": status, "conclusion": conclusion, "id": id,
        });
        let failed = make(10, &head, "publish", "completed", "failure", 1);
        assert!(publish_failed(&[failed.clone()], 10, &head));
        assert!(!publish_failed(&[failed.clone()], 11, &head));
        assert!(!publish_failed(&[failed.clone()], 10, &"b".repeat(40)));
        assert!(!publish_failed(&[make(10, &head, "validate", "completed", "failure", 2)], 10, &head));
        assert!(!publish_failed(&[failed.clone(), make(10, &head, "publish", "in_progress", "", 3)], 10, &head));
        assert!(!publish_failed(&[failed, make(10, &head, "publish", "completed", "success", 4)], 10, &head));
    }
}
