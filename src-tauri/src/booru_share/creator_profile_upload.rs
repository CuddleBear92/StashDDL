//! Explicit, reviewed publication proposals for public creator metadata.
//! Reuse the cache contributor credential and HTTP transport, never overwrite
//! the published map or merge a raw draft. No upload is scheduled in background.
use std::{sync::{Arc, Mutex}, time::{Duration, Instant}};

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::State;

use crate::{core::Core, error::{Error, Result}};
use super::{contribution_token, SUBMITTING};
use super::contribution_upload::{API, GitHub, hash, hex_id, id};

const REPO: &str = "The-Nautilus-Society/Argonaut-Cache";
const OWNER: &str = "The-Nautilus-Society";
const PULL_URL: &str = "https://github.com/The-Nautilus-Society/Argonaut-Cache/pull/";
const MAX_BYTES: usize = 32 * 1024 * 1024;
const REVIEW_AGE: Duration = Duration::from_secs(15 * 60);

static REVIEWED: Mutex<Option<(String, Instant)>> = Mutex::new(None);

// Strict wire shape: a new field needs an explicit privacy review before it
// can be included in a public upload. The backend snapshot validates values.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    format: String,
    version: u32,
    links: Vec<[String; 4]>,
    blacklist: Vec<[String; 4]>,
    booru_queries: Vec<[String; 4]>,
    booru_blacklist: Vec<[String; 4]>,
    display_names: Vec<[String; 4]>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadPreview {
    sha256: String,
    bytes: usize,
    links: usize,
    blacklist: usize,
    booru_queries: usize,
    booru_blacklist: usize,
    display_names: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadReceipt {
    status: &'static str,
    pr_url: String,
    detail: &'static str,
}

fn err(message: &str) -> Error {
    Error::other(message)
}

fn preview(raw: &[u8]) -> Result<UploadPreview> {
    if raw.len() > MAX_BYTES {
        return Err(err("The creator profile snapshot exceeds the 32 MiB upload limit."));
    }
    let value: Snapshot = serde_json::from_slice(raw)
        .map_err(|_| err("Unsupported public creator profile snapshot format."))?;
    if value.format != "argonaut-creator-profiles" || value.version != 1 {
        return Err(err("Unsupported public creator profile snapshot version."));
    }
    Ok(UploadPreview {
        sha256: hash(raw),
        bytes: raw.len(),
        links: value.links.len(),
        blacklist: value.blacklist.len(),
        booru_queries: value.booru_queries.len(),
        booru_blacklist: value.booru_blacklist.len(),
        display_names: value.display_names.len(),
    })
}

async fn snapshot(core: &Arc<Core>) -> Result<Vec<u8>> {
    let core = core.clone();
    tauri::async_runtime::spawn_blocking(move || core.creator_profile_snapshot())
        .await.map_err(|_| err("Could not prepare the public creator profile export."))?
}

fn changed() -> Error {
    err("Creator profiles changed or the review expired. Sync and review the contribution again.")
}

#[tauri::command]
pub async fn preview_creator_profile_upload(core: State<'_, Arc<Core>>) -> Result<UploadPreview> {
    let _submit = SUBMITTING.lock().await;
    *REVIEWED.lock().unwrap() = None;
    let core = core.inner().clone();
    let _work = core.update_gate.begin_work()
        .ok_or_else(|| err("An update is waiting. Try again after it finishes."))?;
    // Fresh published sync is mandatory before review. A failed request must
    // not fall back to a stale local export.
    core.sync_creator_profiles().await?;
    let raw = snapshot(&core).await?;
    let result = preview(&raw)?;
    *REVIEWED.lock().unwrap() = Some((result.sha256.clone(), Instant::now()));
    Ok(result)
}

#[tauri::command]
pub async fn submit_creator_profile_upload(core: State<'_, Arc<Core>>, sha256: String) -> Result<UploadReceipt> {
    let _submit = SUBMITTING.lock().await;
    if !hex_id(&sha256, 64) || !REVIEWED.lock().unwrap().as_ref()
        .is_some_and(|(digest, time)| digest == &sha256 && time.elapsed() <= REVIEW_AGE) {
        return Err(changed());
    }
    let core = core.inner().clone();
    let _work = core.update_gate.begin_work()
        .ok_or_else(|| err("An update is waiting. Try again after it finishes."))?;
    // Check the current publication once more. If it or any local edits add
    // data, require a fresh confirmation instead of silently expanding it.
    core.sync_creator_profiles().await?;
    let raw = snapshot(&core).await?;
    if preview(&raw)?.sha256 != sha256 {
        *REVIEWED.lock().unwrap() = None;
        return Err(changed());
    }

    let mut lease = core.http.network.enter()?;
    let owner = core.clone();
    let token = lease.run(tauri::async_runtime::spawn_blocking(move || contribution_token(&owner.db)))
        .await?.map_err(|_| err("Could not read the cache submission credential."))??
        .ok_or_else(|| err("Add the Argonaut-Cache contributor token in Settings."))?;
    let github = GitHub::new(API, &token, Duration::from_secs(1), core.http.builder()?)?;
    let job = crate::activity::start("creator-profile-contribution", "Sharing creator profiles");
    job.detail("Submitting the reviewed public profile proposal");
    let receipt = lease.run(submit_with(&github, raw)).await??;
    *REVIEWED.lock().unwrap() = None;
    if receipt.status != "closed" {
        // The draft is durable, even if GitHub's optional notification or
        // local follow-up bookkeeping fails. The scheduled dispatcher retries.
        let now = crate::db::now();
        let _ = core.db.set_setting("shared_links_checked", &now.to_string());
        let _ = core.db.set_setting("shared_profiles_followup_until", &(now + 3600).to_string());
        let _ = lease.run(github.notify_dispatcher(&receipt.pr_url)).await;
    }
    Ok(receipt)
}

fn receipt(p: &Value, branch: &str, sha: &str, title: &str, fresh: bool) -> Result<UploadReceipt> {
    let number = p["number"].as_u64().filter(|n| *n != 0)
        .ok_or_else(|| err("GitHub returned an invalid creator profile pull request number."))?;
    let url = format!("{PULL_URL}{number}");
    if p["html_url"].as_str() != Some(url.as_str()) || p["title"] != title
        || p["head"]["sha"] != sha || p["head"]["ref"] != branch
        || p["head"]["repo"]["full_name"] != REPO || p["base"]["ref"] != "main"
        || p["base"]["repo"]["full_name"] != REPO
        || (fresh && (p["state"] != "open" || p["draft"] != true))
    {
        return Err(err("GitHub did not confirm the expected creator profile proposal."));
    }
    let (status, detail) = match p["state"].as_str() {
        Some("open") if p["draft"] == true => ("draft", "The draft is awaiting validation and publication."),
        Some("open") => ("open", "The pull request is open for review, not yet published."),
        Some("closed") => ("closed", "An earlier proposal was closed. Check the repository's publication receipt."),
        _ => return Err(err("GitHub returned an unknown creator profile proposal state.")),
    };
    Ok(UploadReceipt { status, pr_url: url, detail })
}

async fn verify_commit(git: &GitHub, sha: &str, path: &str, title: &str, raw: &[u8]) -> Result<()> {
    // A retry must not reuse a branch with extra or edited files. The pinned
    // commit must contain exactly the proposed addition, and its raw bytes
    // must still match the user's reviewed snapshot.
    let commit = git.get(&format!("commits/{sha}?per_page=2")).await?;
    let invalid = || err("The existing creator profile contribution could not be verified. Check the repository.");
    let parents = commit["parents"].as_array().filter(|p| p.len() == 1).ok_or_else(invalid)?;
    id(&parents[0], "sha")?;
    let files = commit["files"].as_array().filter(|f| f.len() == 1).ok_or_else(invalid)?;
    if commit["sha"] != sha || commit["commit"]["message"] != title
        || files[0]["filename"] != path || files[0]["status"] != "added" {
        return Err(invalid());
    }
    let response = git.send(Method::GET, &format!("contents/{path}?ref={sha}"),
        "application/vnd.github.raw+json", None).await?;
    if git.bytes_limited(response, MAX_BYTES).await? != raw {
        return Err(invalid());
    }
    Ok(())
}

async fn submit_with(git: &GitHub, raw: Vec<u8>) -> Result<UploadReceipt> {
    let digest = preview(&raw)?.sha256;
    let branch = format!("creator-links/contribution-{digest}");
    let path = format!("creator-links/contributions/{digest}.json");
    let title = format!("Creator profile contribution {digest}");
    let pulls_path = format!("pulls?state=all&base=main&head={OWNER}%3A{branch}&per_page=2");

    // A lost HTTP response or closed/cleaned branch must not create a second
    // PR for the same content. Check the immutable previous PR first.
    let pulls = git.get(&pulls_path).await?;
    let rows = pulls.as_array().ok_or_else(|| err("GitHub returned an invalid creator profile proposal list."))?;
    if !rows.is_empty() {
        if rows.len() != 1 {
            return Err(err("Multiple prior creator profile proposals exist. Check the repository."));
        }
        let previous = &rows[0];
        let sha = id(&previous["head"], "sha")?;
        let result = receipt(previous, &branch, &sha, &title, false)?;
        verify_commit(git, &sha, &path, &title, &raw).await?;
        return Ok(result);
    }

    let sha = if let Some(reference) = git.request(Method::GET, &format!("git/ref/heads/{branch}"), None).await? {
        let sha = id(&reference["object"], "sha")?;
        verify_commit(git, &sha, &path, &title, &raw).await?;
        sha
    } else {
        // Base the proposal on the current main but touch exactly one
        // content-addressed proposal file. Published changes in the meantime
        // are safe: the trusted workflow merges the union with current main.
        let main = git.tip().await?;
        if git.request(Method::GET, &format!("contents/{path}?ref={main}"), None).await?.is_some() {
            return Err(err("This creator profile proposal already exists on main. Check the repository."));
        }
        let main_commit = git.get(&format!("git/commits/{main}")).await?;
        let tree = id(&main_commit["tree"], "sha")?;
        let blob = git.blob(raw).await?;
        let tree = id(&git.post("git/trees", json!({"base_tree":tree,"tree":[
            {"path":path,"mode":"100644","type":"blob","sha":blob}
        ]})).await?, "sha")?;
        let identity = json!({"name":"Argonaut Cache Contributor","email":"argonaut-cache@users.noreply.github.com"});
        let sha = id(&git.post("git/commits", json!({"message":title,"tree":tree,"parents":[main],
            "author":identity,"committer":identity})).await?, "sha")?;
        let reference = git.post("git/refs", json!({"ref":format!("refs/heads/{branch}"),"sha":sha})).await?;
        if id(&reference["object"], "sha")? != sha {
            return Err(err("GitHub did not confirm the expected creator profile proposal branch."));
        }
        sha
    };

    let pr = git.post("pulls", json!({"title":title,
        "body":"A public, reviewed Argonaut creator profile metadata proposal. The trusted workflow merges additions and blacklist entries with the current published cache. Do not merge the raw proposal branch.",
        "base":"main","head":branch,"draft":true,"maintainer_can_modify":false})).await?;
    receipt(&pr, &branch, &sha, &title, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};

    const MAIN: &str = "1111111111111111111111111111111111111111";
    const NEXT: &str = "2222222222222222222222222222222222222222";

    fn fixture() -> Vec<u8> {
        serde_json::to_vec(&json!({"format":"argonaut-creator-profiles","version":1,
            "links":[["patreon","1","fanbox","2"]],"blacklist":[],
            "booru_queries":[["patreon","1","danbooru","example_artist"]],
            "booru_blacklist":[],"display_names":[["patreon","1","text","Example Artist"]]})).unwrap()
    }

    #[test]
    fn preview_rejects_private_or_unknown_fields_and_counts_public_names() {
        let raw = fixture();
        let p = preview(&raw).unwrap();
        assert_eq!((p.links,p.booru_queries,p.display_names), (1,1,1));
        assert_eq!(p.sha256, hash(&raw));
        let mut value: Value = serde_json::from_slice(&raw).unwrap();
        value["followed"] = json!(true);
        assert!(preview(&serde_json::to_vec(&value).unwrap()).is_err());
    }

    // All requests go to this loopback fake GitHub, never to the real repo.
    async fn run(retry: bool, tamper: bool) {
        let raw = fixture();
        let staged = raw.clone();
        let digest = hash(&raw);
        let branch = format!("creator-links/contribution-{digest}");
        let file = format!("creator-links/contributions/{digest}.json");
        let title = format!("Creator profile contribution {digest}");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let git = GitHub::new(&origin, "mock-token", Duration::ZERO,
            reqwest::Client::builder().no_proxy()).unwrap();
        let server = tokio::spawn(async move {
            let n = if retry { if tamper { 2 } else { 3 } } else { 10 };
            for _ in 0..n {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut received = vec![];
                let (end, len) = loop {
                    let mut buf = [0; 2048];
                    let count = socket.read(&mut buf).await.unwrap();
                    assert!(count != 0);
                    received.extend_from_slice(&buf[..count]);
                    if let Some(i) = received.windows(4).position(|x| x == b"\r\n\r\n") {
                        let end = i + 4;
                        let headers = std::str::from_utf8(&received[..end]).unwrap();
                        let len = headers.lines().find_map(|line| {
                            let (k,v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().unwrap())
                        }).unwrap_or(0);
                        break (end,len);
                    }
                };
                while received.len() < end+len {
                    let mut buf = [0; 2048];
                    let count = socket.read(&mut buf).await.unwrap();
                    assert!(count != 0);
                    received.extend_from_slice(&buf[..count]);
                }
                let headers = std::str::from_utf8(&received[..end]).unwrap();
                assert!(headers.to_ascii_lowercase().contains("authorization: bearer mock-token"));
                let mut line = headers.lines().next().unwrap().split_whitespace();
                let method = line.next().unwrap();
                let path = line.next().unwrap().trim_start_matches('/').split('?').next().unwrap();
                let body = || serde_json::from_slice::<Value>(&received[end..end+len]).unwrap();
                let pr = json!({"number":42,"html_url":format!("{PULL_URL}42"),"title":title,
                    "draft":true,"state":if retry {"closed"} else {"open"},
                    "head":{"ref":branch,"sha":NEXT,"repo":{"full_name":REPO}},
                    "base":{"ref":"main","repo":{"full_name":REPO}}});
                let mut status = "200 OK";
                let response = match (method,path) {
                    ("GET","pulls") => if retry {json!([pr])} else {json!([])},
                    ("GET","git/ref/heads/main") => json!({"object":{"sha":MAIN}}),
                    ("GET",p) if p == format!("git/ref/heads/{branch}") || p == format!("contents/{file}") && !retry => {
                        status = "404 Not Found"; json!(null)
                    }
                    ("GET",p) if p == format!("git/commits/{MAIN}") => json!({"tree":{"sha":MAIN}}),
                    ("GET",p) if p == format!("commits/{NEXT}") => json!({"sha":NEXT,
                        "commit":{"message":title},"parents":[{"sha":MAIN}],"files":[
                            {"filename":if tamper {"README.md"} else {file.as_str()},"status":"added"}]}),
                    ("GET",p) if p == format!("contents/{file}") && retry => {
                        let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",raw.len());
                        socket.write_all(header.as_bytes()).await.unwrap();
                        socket.write_all(&raw).await.unwrap();
                        continue;
                    }
                    ("POST","git/blobs") => {
                        assert_eq!(STANDARD.decode(body()["content"].as_str().unwrap()).unwrap(),raw);
                        json!({"sha":MAIN})
                    }
                    ("POST","git/trees") => {
                        assert_eq!(body(),json!({"base_tree":MAIN,"tree":[{"path":file,"mode":"100644","type":"blob","sha":MAIN}]}));
                        json!({"sha":MAIN})
                    }
                    ("POST","git/commits") => {
                        assert_eq!(body()["parents"],json!([MAIN]));
                        assert_eq!(body()["message"],title);
                        json!({"sha":NEXT})
                    }
                    ("POST","git/refs") => {
                        assert_eq!(body()["ref"],format!("refs/heads/{branch}"));
                        assert_eq!(body()["sha"],NEXT);
                        json!({"object":{"sha":NEXT}})
                    }
                    ("POST","pulls") => {
                        assert_eq!(body()["head"],branch);
                        assert_eq!(body()["base"],"main");
                        assert_eq!(body()["draft"],true);
                        pr
                    }
                    _ => panic!("unexpected request {method} {path}"),
                }.to_string();
                let header = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",response.len());
                socket.write_all(header.as_bytes()).await.unwrap();
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let result = tokio::time::timeout(Duration::from_secs(10), submit_with(&git, staged)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2),server).await.unwrap().unwrap();
        if tamper { assert!(result.is_err()); }
        else {
            let receipt = result.unwrap();
            assert_eq!(receipt.pr_url,format!("{PULL_URL}42"));
            assert_eq!(receipt.status,if retry {"closed"} else {"draft"});
        }
    }

    #[tokio::test]
    async fn creates_single_file_draft_and_recovers_closed_receipt() {
        run(false,false).await;
        run(true,false).await;
        run(true,true).await;
    }
}
