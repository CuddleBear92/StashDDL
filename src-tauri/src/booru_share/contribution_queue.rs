//! One explicitly opted-in upload queue. Its state lives in the profile,
//! not a renderer page, and publication is verified against the public feed.
use super::*;
use std::collections::BTreeMap;
use std::time::Duration;

const KEY: &str = "booru_contribution_queue_v1";
const PAUSED: &str = "booru_contribution_queue_paused";
const RETRY_KEY: &str = "booru_contribution_retry_requests_v1";
const CHECK_INTERVAL: i64 = 60 * 60;
const WEEK: i64 = 7 * 24 * 60 * 60;
const GROWTH: u64 = 500_000;
const PUBLICATION_TIMEOUT: i64 = 12 * 60 * 60;
const PR_CHECK_INTERVAL: i64 = 15 * 60;

static RUN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
// Retry requests use a short independent lock so the UI never waits on RUN's network/export work.
static RETRIES: std::sync::Mutex<()> = std::sync::Mutex::new(());
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SiteResult {
    checked_at: i64,
    posts: u64,
    message: String,
    #[serde(default)]
    failed: bool,
    url: Option<String>,
    #[serde(default)]
    proposal_digest: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pending {
    site: String,
    started_at: i64,
    archives: Vec<(String, String)>,
    replace: Vec<String>,
    posts: u64,
    url: Option<String>,
    #[serde(default)]
    digest: Option<String>,
    #[serde(default)]
    last_checked_at: i64,
    #[serde(default)]
    growth_baseline: Option<GrowthBaseline>,
}

impl Pending {
    fn published(&self, manifest: &Manifest) -> bool {
        let Some(pack) = manifest
            .packs
            .iter()
            .find(|p| p.booru.as_deref() == Some(self.site.as_str()))
        else {
            return false;
        };
        !self.archives.is_empty()
            && self.archives.iter().all(|(name, digest)| {
                pack.files
                    .iter()
                    .any(|f| &f.file == name && &f.sha256 == digest)
            })
            && self
                .replace
                .iter()
                .all(|name| !pack.files.iter().any(|f| &f.file == name))
    }
}

/// Local live counts captured immediately before an upload begins. A rejected
/// or unconfirmed submission never replaces the previous verified baseline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrowthBaseline {
    at: i64,
    total: Option<crate::booru_cache_stats::CacheCounts>,
    site: Option<crate::booru_cache_stats::CacheCounts>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Queue {
    sites: Vec<String>,
    batch_sites: Option<Vec<String>>,
    automatic: bool,
    remaining: VecDeque<String>,
    results: BTreeMap<String, SiteResult>,
    pending: Option<Pending>, // legacy/in-flight receipt, moved to awaiting on next tick
    awaiting: BTreeMap<String, Pending>,
    phase: String,
    error: Option<String>,
    last_schedule_check: i64,
    growth_baselines: BTreeMap<String, GrowthBaseline>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ContributionQueueStatus {
    #[serde(flatten)]
    queue: Queue,
    paused: bool,
}

fn load(core: &Core) -> Result<Queue> {
    Ok(match core.db.get_setting(KEY)? {
        Some(raw) => serde_json::from_str(&raw)?,
        None => Queue::default(),
    })
}

fn save(core: &Core, state: &Queue) -> Result<()> {
    core.db.set_setting(KEY, &serde_json::to_string(state)?)
}

fn read_retries(core: &Core) -> Result<Vec<String>> {
    Ok(match core.db.get_setting(RETRY_KEY)? {
        Some(raw) => serde_json::from_str(&raw)?,
        None => Vec::new(),
    })
}

fn load_with_retries(core: &Core, consume: bool) -> Result<Queue> {
    let _guard = RETRIES.lock().unwrap();
    let mut state = load(core)?;
    let retries = read_retries(core)?;
    if !retries.is_empty() {
        for site in retries {
            // An already-consumed or no-longer-failed request is harmless.
            let _ = state.retry_site(site);
        }
        if consume {
            // Save before clearing; a restart between writes cannot duplicate a site.
            save(core, &state)?;
            core.db.set_setting(RETRY_KEY, "[]")?;
        }
    }
    Ok(state)
}

fn paused(core: &Core) -> Result<bool> {
    Ok(core.db.get_setting(PAUSED)?.as_deref() == Some("1"))
}

fn pause(core: &Core, value: bool) -> Result<()> {
    core.db.set_setting(PAUSED, if value { "1" } else { "0" })?;
    WAKE.notify_one();
    Ok(())
}

pub(crate) fn contribution_queue_status(core: &Core) -> Result<ContributionQueueStatus> {
    Ok(ContributionQueueStatus {
        queue: load_with_retries(core, false)?,
        paused: paused(core)?,
    })
}

fn valid_site(site: &str) -> bool {
    !site.is_empty()
        && site.len() <= 32
        && site
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && Booru::parse(site).is_some_and(|b| b.key() == site && b.def().group.is_none())
}

pub(crate) fn configure_contribution_queue(
    core: &Core,
    sites: Vec<String>,
    automatic: bool,
    one_shot: bool,
) -> Result<()> {
    let _guard = RUN
        .try_lock()
        .map_err(|_| Error::other("Wait for the active contribution step to finish."))?;
    let mut state = load_with_retries(core, true)?;
    if state.pending.is_some() || !state.remaining.is_empty() {
        return Err(Error::other(
            "Finish or stop the existing contribution queue first.",
        ));
    }
    if !contribution_token_saved(&core.db)? {
        return Err(Error::other(
            "Add the Argonaut-Cache submission token in Settings → Shared Cache.",
        ));
    }
    if sites.is_empty() || sites.len() > Booru::all().len() || sites.iter().any(|s| !valid_site(s))
    {
        return Err(Error::other("Choose valid Booru sites to share."));
    }
    state.configure_batch(sites, automatic, one_shot);
    state.error = None;
    state.last_schedule_check = now();
    save(core, &state)?;
    pause(core, false)
}

/// Queue one or all terminal failed sites without waiting for the active export/upload.
pub(crate) fn retry_contribution_site(core: &Core, site: Option<String>) -> Result<usize> {
    let _guard = RETRIES.lock().unwrap();
    if !contribution_token_saved(&core.db)? {
        return Err(Error::other("Add the cache submission token before sharing."));
    }
    let mut state = load(core)?;
    let mut retries = read_retries(core)?;
    let idle = state.remaining.is_empty() && state.pending.is_none() && retries.is_empty();
    let added = state.enqueue_retries(&mut retries, site)?;
    if added == 0 { return Ok(0); }
    core.db.set_setting(RETRY_KEY, &serde_json::to_string(&retries)?)?;
    if idle { pause(core, false)?; } else { WAKE.notify_one(); }
    Ok(added)
}

pub(crate) fn set_contribution_queue_paused(core: &Core, value: bool) -> Result<()> {
    // Pausing during preparation lets that local step finish but prevents the
    // next upload. An already-started request cannot be undone here.
    pause(core, value)
}

pub(crate) fn stop_contribution_queue(core: &Core) -> Result<()> {
    let _guard = RUN
        .try_lock()
        .map_err(|_| Error::other("Wait for the active contribution step to finish."))?;
    if !paused(core)? {
        return Err(Error::other("Pause the contribution queue first."));
    }
    let _retry_guard = RETRIES.lock().unwrap();
    let mut state = load(core)?;
    core.db.set_setting(RETRY_KEY, "[]")?;
    // This only cancels local work. A created pull request is never deleted
    // or rejected automatically, even if the user's client was interrupted.
    state.remaining.clear();
    state.recover_pending();
    state.automatic = false;
    state.error = None;
    state.phase = "Stopped".into();
    save(core, &state)
}

/// Delete a site's cache without allowing a queued import/export to race it.
pub(crate) fn clear_local_booru_cache(core: &Core, site: &str) -> Result<usize> {
    let board = Booru::parse(site).filter(|b| b.key() == site)
        .ok_or_else(|| Error::other("Unknown Booru."))?;
    if core.settings().boorus.cache_fill_account(board).is_some() {
        return Err(Error::other("Turn off Background Cache Fill for this site first, then save Settings."));
    }
    let _work = core.update_gate.begin_work().ok_or_else(|| Error::other("An update is waiting."))?;
    let _run = RUN.try_lock().map_err(|_| Error::other("Wait for the current contribution step to finish."))?;
    let _retry = RETRIES.lock().unwrap();
    let _import = ImportJob::try_start(Some(site.to_owned()))
        .ok_or_else(|| Error::other("Wait for the current cache import to finish."))?;
    _import.report("clearing", 0, 0, "");
    let job = crate::activity::start("booru-cache-clear", "Clearing local Booru cache");
    job.detail(site);
    let _export = EXPORT.try_lock().map_err(|_| Error::other("Wait for the cache export to finish."))?;
    let _fill = crate::booru_fill::pause_for_recount();
    if core.settings().boorus.cache_fill_account(board).is_some() {
        return Err(Error::other("Turn off Background Cache Fill for this site first, then save Settings."));
    }
    let mut state = load(core)?;
    if state.pending.as_ref().is_some_and(|p| p.site == site) || state.awaiting.contains_key(site) {
        return Err(Error::other("Wait until this site's submitted contribution is resolved."));
    }
    let mut retries = read_retries(core)?;
    retries.retain(|key| key != site);
    state.sites.retain(|key| key != site);
    if let Some(batch) = &mut state.batch_sites { batch.retain(|key| key != site); }
    state.remaining.retain(|key| key != site);
    state.results.remove(site);
    state.growth_baselines.remove(site);
    if state.sites.is_empty() { state.automatic = false; }
    state.update_phase();
    let mut conn = core.db.conn()?;
    let tx = conn.write_transaction()?;
    let removed = clear_site_rows(&tx, site)?;
    for (key, value) in [(KEY, serde_json::to_string(&state)?), (RETRY_KEY, serde_json::to_string(&retries)?)] {
        tx.execute("INSERT INTO settings(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, value])?;
    }
    tx.commit()?;
    WAKE.notify_one();
    Ok(removed)
}

fn count_site(core: &Core, site: &str) -> Result<u64> {
    Ok(core.db.conn()?.query_row(
        "SELECT COUNT(*) FROM booru_posts WHERE booru = ?1 AND via_hydrus = 0",
        [site],
        |r| r.get::<_, i64>(0),
    )? as u64)
}

async fn exportable_count(core: &Arc<Core>, site: &str) -> Result<u64> {
    let core = core.clone();
    let site = site.to_owned();
    tauri::async_runtime::spawn_blocking(move || count_site(&core, &site))
        .await
        .map_err(|e| Error::other(e.to_string()))?
}

fn due(last: Option<&SiteResult>, posts: u64, at: i64) -> bool {
    last.is_none_or(|last| {
        at.saturating_sub(last.checked_at) >= WEEK
            || (!last.failed && posts.saturating_sub(last.posts) >= GROWTH)
    })
}

impl Queue {
    fn configure_batch(&mut self, sites: Vec<String>, automatic: bool, one_shot: bool) {
        let mut seen = HashSet::new();
        let sites: Vec<_> = sites.into_iter().filter(|site| seen.insert(site.clone())).collect();
        if one_shot { self.batch_sites = Some(sites); }
        else { self.sites = sites; self.automatic = automatic; self.batch_sites = None; }
        self.remaining = self.batch_sites.as_ref().unwrap_or(&self.sites).iter()
            .filter(|site| !self.awaiting.contains_key(*site)).cloned().collect();
        self.update_phase();
    }

    fn confirm_growth(&mut self, receipt: &Pending) {
        if let Some(baseline) = &receipt.growth_baseline {
            if self.growth_baselines.get(&receipt.site).is_none_or(|old| old.at <= baseline.at) {
                self.growth_baselines.insert(receipt.site.clone(), baseline.clone());
            }
        }
    }

    fn enqueue_retries(&mut self, retries: &mut Vec<String>, site: Option<String>) -> Result<usize> {
        let all = site.is_none();
        let requested: Vec<_> = match site {
            Some(site) => vec![site],
            None => self.results.iter().filter(|(_, result)| result.failed)
                .map(|(site, _)| site.clone()).collect(),
        };
        let before = retries.len();
        for site in requested {
            if retries.contains(&site) { continue; }
            match self.retry_site(site.clone()) {
                Ok(()) => retries.push(site),
                Err(_) if all => continue, // a newer receipt or existing queue entry wins
                Err(error) => return Err(error),
            }
        }
        Ok(retries.len() - before)
    }

    fn retry_site(&mut self, site: String) -> Result<()> {
        if !valid_site(&site) || self.pending.as_ref().is_some_and(|p| p.site == site)
            || self.remaining.contains(&site) || self.awaiting.contains_key(&site)
            || !self.results.get(&site).is_some_and(|r| r.failed)
        {
            return Err(Error::other("Only a failed contribution that is not already queued can be retried."));
        }
        let idle = self.remaining.is_empty() && self.pending.is_none();
        self.remaining.push_back(site);
        if idle {
            self.error = None;
            self.update_phase();
        }
        Ok(())
    }

    fn recover_pending(&mut self) {
        if let Some(receipt) = self.pending.take() {
            self.record_submission(receipt);
        }
    }

    fn record_submission(&mut self, receipt: Pending) {
        self.remaining.retain(|site| site != &receipt.site);
        self.results.remove(&receipt.site);
        self.awaiting.insert(receipt.site.clone(), receipt);
        self.error = None;
        self.update_phase();
        WAKE.notify_one();
    }

    fn update_phase(&mut self) {
        self.phase = if !self.remaining.is_empty() {
            "Queued"
        } else if !self.awaiting.is_empty() {
            "Uploads finished; awaiting publication"
        } else if self.batch_sites.as_ref().unwrap_or(&self.sites).iter().any(|site| self.results.get(site).is_some_and(|r| r.failed)) {
            "Finished with issues"
        } else {
            "Up to date"
        }.into();
    }
}

fn finish(state: &mut Queue, site: String, posts: u64, message: &str, url: Option<String>) {
    state.remaining.retain(|key| key != &site);
    state.results.insert(
        site,
        SiteResult {
            checked_at: now(),
            posts,
            message: message.into(),
            failed: false,
            url,
            proposal_digest: None,
        },
    );
    state.update_phase();
    state.error = None;
    WAKE.notify_one();
}

fn halt(core: &Core, state: &mut Queue, message: String) -> Result<()> {
    state.error = Some(message);
    state.phase = "Needs attention".into();
    save(core, state)?;
    pause(core, true)
}

fn release_ticket(id: &str) {
    PREPARED_TICKETS
        .lock()
        .unwrap()
        .retain(|entry| entry.id != id);
}

async fn tick(core: &Arc<Core>) -> Result<()> {
    let Ok(_guard) = RUN.try_lock() else {
        return Ok(());
    };
    let mut state = load_with_retries(core, true)?;
    if !available(core) {
        return Ok(());
    }
    // An interrupted network submission may already exist remotely. Keep its
    // receipt, avoid resubmitting that site, and continue independent uploads.
    if state.pending.is_some() {
        state.recover_pending();
        save(core, &state)?;
    }
    if !state.awaiting.is_empty() {
        if let Ok((published, _)) = contribution_base(&core.http).await {
            // Fetch the public workflow list once for this batch, not once per PR.
            // If GitHub rate-limits it, the existing manifest/PR checks still work.
            let mut runs = None;
            if state.awaiting.values().any(|p| !p.published(&published.manifest)
                && now().saturating_sub(p.started_at.max(p.last_checked_at)) >= PR_CHECK_INTERVAL)
            {
                if let (Ok(Some(token)), Ok(mut lease), Ok(builder)) =
                    (contribution_token(&core.db), core.http.network.enter(), core.http.builder())
                {
                    runs = lease.run(contribution_upload::publish_runs(&token, builder)).await
                        .ok().and_then(|r| r.ok());
                }
            }
            for (site, pending) in state.awaiting.clone() {
                if pending.published(&published.manifest) {
                    if let Err(e) = dirty::confirm(&core.db, &site, &published.manifest) {
                        log::warn!("Could not record cache publication for {site}: {e}");
                        continue;
                    }
                    state.confirm_growth(&pending);
                    state.awaiting.remove(&site);
                    finish(&mut state, site, pending.posts, "Published and verified", pending.url);
                } else if now().saturating_sub(pending.started_at.max(pending.last_checked_at)) >= PR_CHECK_INTERVAL {
                    state.awaiting.get_mut(&site).unwrap().last_checked_at = now();
                    let mut result = SiteResult {
                        checked_at: now(), posts: pending.posts,
                        message: "Publication unconfirmed; checking the draft".into(),
                        failed: true, url: pending.url.clone(),
                        proposal_digest: pending.digest.clone(),
                    };
                    // Retry only after GitHub confirms the exact publish run failed,
                    // the proposal is closed, or it was never opened.
                    // A credential or connectivity failure here must not
                    // prevent the rest of the site's queue from progressing.
                    let mut still_open = true;
                    if let (Ok(Some(token)), Ok(mut lease), Ok(builder)) =
                        (contribution_token(&core.db), core.http.network.enter(), core.http.builder())
                    {
                        if let Ok(Ok(found)) = lease.run(contribution_upload::inspect_draft(
                            &token, &site, pending.digest.as_deref(), pending.url.as_deref(), runs.as_deref().unwrap_or(&[]), builder,
                        )).await {
                            match found {
                                Some((contribution_upload::DraftStatus::Open, url)) => {
                                    result.url = Some(url.clone());
                                    state.awaiting.get_mut(&site).unwrap().url = Some(url);
                                }
                                other => {
                                    let failed = other.as_ref().is_some_and(|(status, _)|
                                        *status == contribution_upload::DraftStatus::Failed);
                                    if other.is_none() { result.proposal_digest = None; }
                                    result.url = other.map(|(_, url)| url);
                                    result.message = if failed {
                                        "Validation or publication failed; eligible to retry"
                                    } else {
                                        "Draft not published; eligible to retry"
                                    }.into();
                                    state.awaiting.remove(&site);
                                    still_open = false;
                                }
                            }
                        }
                    }
                    if !still_open || now().saturating_sub(pending.started_at) >= PUBLICATION_TIMEOUT {
                        state.results.insert(site, result);
                    }
                    state.update_phase();
                }
            }
            save(core, &state)?;
        }
    }
    if paused(core)? {
        return Ok(());
    }
    if state.remaining.is_empty()
        && state.automatic
        && now().saturating_sub(state.last_schedule_check) >= CHECK_INTERVAL
    {
        // Prefer the existing live snapshot as a cheap upper bound, with an
        // exact exportable-row count before triggering the growth threshold.
        let at = now();
        let snapshot = crate::booru_cache_stats::read(core)?.filter(|s| s.live);
        for site in &state.sites {
            if state.awaiting.contains_key(site) { continue; }
            let last = state.results.get(site);
            if due(last, 0, at)
                || (snapshot
                    .as_ref()
                    .and_then(|s| s.sites.get(site))
                    .is_none_or(|c| due(last, c.posts, at))
                    && due(last, exportable_count(core, site).await?, at))
            {
                state.remaining.push_back(site.clone());
            }
        }
        if !state.remaining.is_empty() { state.batch_sites = None; }
        state.last_schedule_check = at;
        save(core, &state)?;
    }
    let Some(site) = state.remaining.front().cloned() else {
        return Ok(());
    };
    if progress().is_some()
        || crate::activity::jobs()
            .iter()
            .any(|j| j.kind == "booru-export")
    {
        return Ok(());
    }
    if !contribution_token_saved(&core.db)? {
        return halt(
            core,
            &mut state,
            "Add the cache submission token before sharing.".into(),
        );
    }
    state.phase = format!("Syncing and preparing {site}");
    state.error = None;
    save(core, &state)?;
    let (prepared, posts) = match core.prepare_booru_contribution(site.clone()).await {
        Ok(value) => value,
        Err(e) => {
            let message = e.to_string();
            if !available(core)
                || matches!(
                    &e,
                    Error::NetworkPaused | Error::Http(_) | Error::Unreachable(_)
                )
                || message.contains("already running")
                || message.contains("changed during export")
            {
                state.phase = "Waiting to retry preparation".into();
                save(core, &state)?;
                return Ok(());
            }
            // No remote write has been attempted. Record this site's failure,
            // but don't force the user to babysit unrelated selected sites.
            finish(
                &mut state,
                site.clone(),
                0,
                &format!("Not submitted: {message}"),
                None,
            );
            state.results.get_mut(&site).unwrap().failed = true;
            if state.remaining.is_empty() {
                state.phase = "Finished with issues".into();
            }
            return save(core, &state);
        }
    };
    let Some(prepared) = prepared else {
        // Use verified snapshot count; no second full-site count.
        finish(
            &mut state,
            site,
            posts,
            "Already matches the published cache",
            None,
        );
        return save(core, &state);
    };
    let id = prepared.prepared_id;
    if paused(core)? || !available(core) {
        release_ticket(&id);
        state.phase = "Queued".into();
        return save(core, &state);
    }
    // If the feed advanced while the local preparation completed, discard
    // the temporary ticket without ever opening a stale draft.
    let (latest_manifest, latest) = match contribution_base(&core.http).await {
        Ok(value) => value,
        Err(e) => {
            release_ticket(&id);
            return Err(e);
        }
    };
    let raw = PREPARED_TICKETS
        .lock()
        .unwrap()
        .iter()
        .find(|e| e.id == id)
        .map(|e| e.proposal.clone())
        .ok_or_else(|| Error::other("Prepared contribution is missing"))?;
    let proposal: Proposal = serde_json::from_slice(&raw)?;
    let current = match &proposal.base_site_sha256 {
        Some(expected) => site_digest(&latest_manifest.manifest, &site)? == *expected,
        None => proposal.base_manifest_sha256 == latest,
    };
    if !current || paused(core)? || !available(core) {
        release_ticket(&id);
        state.phase = "Waiting to retry preparation".into();
        return save(core, &state);
    }
    let digest = {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(&raw))
    };
    // An unchanged rejected proposal would just reopen the same exact receipt;
    // the dispatcher deliberately never retries an attempted head automatically.
    if let Some(previous) = state.results.get_mut(&site).filter(|r|
        r.failed && r.proposal_digest.as_deref() == Some(digest.as_str()))
    {
        release_ticket(&id);
        previous.message = "Same proposal already failed; review or rerun its GitHub validation".into();
        previous.checked_at = now();
        state.remaining.retain(|key| key != &site);
        state.update_phase();
        return save(core, &state);
    }
    let archives = proposal
        .archives
        .iter()
        .map(|name| {
            let digest = contribution_upload::archive_digest(name, &site)
                .ok_or_else(|| Error::other("Invalid prepared archive name"))?;
            Ok((name.clone(), digest.to_owned()))
        })
        .collect::<Result<Vec<_>>>()?;
    // Persist the exact receipt *before* opening a network write. After an
    // interrupted upload or restart, observe rather than submit a second PR.
    let started_at = now();
    // Existing live counters are cheap to read; never scan millions of posts
    // here. If the user has not counted the cache, leave the baseline unknown.
    let snapshot = match crate::booru_cache_stats::read(core) {
        Ok(snapshot) => snapshot.filter(|snapshot| snapshot.live),
        Err(error) => {
            log::warn!("Could not capture cache growth baseline: {error}");
            None
        }
    };
    let growth_baseline = Some(GrowthBaseline {
        at: started_at,
        site: snapshot.as_ref().map(|s| s.sites.get(&site).cloned().unwrap_or_default()),
        total: snapshot.map(|s| s.total),
    });
    state.pending = Some(Pending {
        site,
        started_at,
        archives,
        replace: proposal.replace,
        posts,
        url: None,
        digest: Some(digest),
        last_checked_at: 0,
        growth_baseline,
    });
    state.phase = "Submitting draft".into();
    save(core, &state)?;
    match core.submit_prepared_booru_contribution(id.clone()).await {
        Ok(url) => {
            let mut receipt = state.pending.take().unwrap();
            receipt.url = Some(url);
            state.record_submission(receipt);
            save(core, &state)
        }
        Err(e) => {
            release_ticket(&id);
            let message = e.to_string();
            // These two explicit pre-PR failures prove this invocation did
            // not open a draft. Refresh and rebuild instead of asking the user.
            if message == contribution_upload::STALE_BASE
                || message == contribution_upload::STALE_TIP
            {
                state.pending = None;
                state.phase = "Feed changed; retrying preparation".into();
                return save(core, &state);
            }
            // Even a failed response can follow a successful remote write.
            // Keep the expected archives and check the feed; never double-submit.
            log::info!("Cache submission could not be confirmed: {e}");
            state.recover_pending();
            save(core, &state)
        }
    }
}

pub(super) fn spawn(core: Arc<Core>) {
    tauri::async_runtime::spawn(async move {
        loop {
            if let Err(e) = tick(&core).await {
                log::info!("Booru contribution queue: {e}");
            }
            // Poll the public manifest only while awaiting publication; empty
            // automatic queues evaluate the hourly schedule without exporting.
            let wait = if !paused(&core).unwrap_or(true)
                && load(&core).is_ok_and(|s| s.pending.is_some() || !s.awaiting.is_empty() || !s.remaining.is_empty())
            {
                60
            } else {
                300
            };
            let _ = tokio::time::timeout(Duration::from_secs(wait), WAKE.notified()).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_shot_all_sites_retains_the_recurring_selection() {
        let mut queue = Queue { sites: vec!["danbooru".into()], automatic: true, ..Default::default() };
        queue.configure_batch(vec!["danbooru".into(),"e621".into(),"e621".into()], false, true);
        assert_eq!(queue.sites, vec!["danbooru"]);
        assert!(queue.automatic);
        assert_eq!(queue.batch_sites.as_deref().unwrap(), ["danbooru","e621"]);
        assert_eq!(queue.remaining, VecDeque::from(["danbooru".to_owned(),"e621".to_owned()]));
        queue.configure_batch(vec!["gelbooru".into()], false, false);
        assert_eq!(queue.sites, vec!["gelbooru"]);
        assert!(!queue.automatic && queue.batch_sites.is_none());
    }

    #[test]
    fn growth_baseline_survives_restart_and_only_advances_for_verified_receipts() {
        let mut queue = Queue::default();
        let baseline = GrowthBaseline {
            at: 10,
            total: Some(crate::booru_cache_stats::CacheCounts { posts: 100, ..Default::default() }),
            site: Some(crate::booru_cache_stats::CacheCounts { posts: 25, ..Default::default() }),
        };
        let mut receipt = Pending {
            site: "danbooru".into(), started_at: 10, archives: vec![], replace: vec![],
            posts: 25, url: Some("pr".into()), digest: None, last_checked_at: 0,
            growth_baseline: Some(baseline.clone()),
        };
        queue.record_submission(receipt.clone());
        assert!(queue.growth_baselines.is_empty());
        let mut queue: Queue = serde_json::from_str(&serde_json::to_string(&queue).unwrap()).unwrap();
        queue.confirm_growth(&queue.awaiting["danbooru"].clone());
        assert_eq!(queue.growth_baselines["danbooru"], baseline);
        receipt.growth_baseline.as_mut().unwrap().at = 5;
        queue.confirm_growth(&receipt);
        assert_eq!(queue.growth_baselines["danbooru"], baseline);
        receipt.growth_baseline = Some(GrowthBaseline { at: 20, total: None, site: None });
        queue.confirm_growth(&receipt);
        assert_eq!(queue.growth_baselines["danbooru"].at, 20);
        assert!(queue.growth_baselines["danbooru"].total.is_none());
        // Older saved queues/receipts have no baseline, not a fabricated zero.
        let legacy: Queue = serde_json::from_str("{}").unwrap();
        assert!(legacy.growth_baselines.is_empty());
    }

    #[test]
    fn retry_only_failed_site_preserves_config_and_other_receipts() {
        let mut queue = Queue {
            sites: vec!["atfbooru".into(), "danbooru".into()],
            automatic: true,
            ..Default::default()
        };
        queue.remaining.push_back("tbib".into());
        queue.phase = "Syncing and preparing tbib".into();
        queue.results.insert("atfbooru".into(), SiteResult { failed: true, ..Default::default() });
        queue.results.insert("danbooru".into(), SiteResult::default());
        queue.awaiting.insert("e621".into(), Pending {
            site: "e621".into(), started_at: 1, archives: vec![], replace: vec![],
            posts: 0, url: Some("pr".into()), digest: None, last_checked_at: 0, growth_baseline: None,
        });
        assert!(queue.retry_site("danbooru".into()).is_err());
        queue.retry_site("atfbooru".into()).unwrap();
        assert_eq!(queue.remaining, VecDeque::from(["tbib".to_owned(), "atfbooru".to_owned()]));
        assert_eq!(queue.phase, "Syncing and preparing tbib");
        // Recovery reads the same persisted queue; a saved retry cannot duplicate it.
        let raw = serde_json::to_string(&queue).unwrap();
        let mut queue: Queue = serde_json::from_str(&raw).unwrap();
        assert_eq!(queue.sites, vec!["atfbooru", "danbooru"]);
        assert!(queue.automatic);
        assert!(queue.awaiting.contains_key("e621"));
        assert!(queue.retry_site("atfbooru".into()).is_err());
    }

    #[test]
    fn retry_all_appends_failed_sites_without_requeuing_in_flight_or_successes() {
        let mut queue = Queue {
            sites: vec!["danbooru".into(), "tbib".into()],
            remaining: VecDeque::from(["tbib".into()]),
            phase: "Syncing and preparing tbib".into(),
            automatic: true,
            ..Default::default()
        };
        for site in ["atfbooru", "danbooru", "tbib", "e621"] {
            queue.results.insert(site.into(), SiteResult { failed: true, ..Default::default() });
        }
        queue.results.insert("gelbooru".into(), SiteResult::default());
        queue.awaiting.insert("e621".into(), Pending {
            site: "e621".into(), started_at: 1, archives: vec![], replace: vec![],
            posts: 0, url: None, digest: None, last_checked_at: 0, growth_baseline: None,
        });
        let mut retries = vec![];
        assert_eq!(queue.enqueue_retries(&mut retries, Some("atfbooru".into())).unwrap(), 1);
        assert_eq!(queue.enqueue_retries(&mut retries, None).unwrap(), 1);
        assert_eq!(queue.enqueue_retries(&mut retries, None).unwrap(), 0);
        assert_eq!(retries, ["atfbooru", "danbooru"]);
        assert_eq!(queue.remaining, VecDeque::from(["tbib".to_owned(), "atfbooru".to_owned(), "danbooru".to_owned()]));
        assert_eq!(queue.phase, "Syncing and preparing tbib");
        assert_eq!(queue.sites, ["danbooru", "tbib"]);
        assert!(queue.automatic && queue.awaiting.contains_key("e621"));
    }

    #[test]
    fn growth_or_week_is_due_and_exact_publication_is_required() {
        let last = SiteResult {
            checked_at: 100,
            posts: 1_000_000,
            ..Default::default()
        };
        assert!(!due(Some(&last), 1_499_999, 100 + WEEK - 1));
        assert!(due(Some(&last), 1_500_000, 100));
        assert!(due(Some(&last), 1_000_000, 100 + WEEK));
        let p = Pending {
            site: "danbooru".into(),
            started_at: 1,
            archives: vec![("new.7z".into(), "abc".into())],
            replace: vec!["old.7z".into()],
            posts: 2,
            url: None,
            digest: None,
            last_checked_at: 0,
            growth_baseline: None,
        };
        let file = |name: &str, hash: &str| PackFile {
            file: name.into(),
            sha256: hash.into(),
            bytes: 1,
            posts: 1,
            content: None,
        };
        let mut manifest = Manifest {
            format: FORMAT.into(),
            version: PACK_V2,
            exported: 1,
            packs: vec![PackInfo {
                booru: Some("danbooru".into()),
                label: "Danbooru".into(),
                posts: 2,
                tags: 0,
                media_counts: None,
                hash_counts: None,
                files: vec![file("new.7z", "wrong")],
                fill: vec![],
            }],
        };
        assert!(!p.published(&manifest));
        manifest.packs[0].files = vec![file("new.7z", "abc"), file("old.7z", "def")];
        assert!(!p.published(&manifest));
        manifest.packs[0].files.pop();
        assert!(p.published(&manifest));
        let roundtrip: Pending = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert!(roundtrip.published(&manifest));

        let mut state = Queue::default();
        state.sites = vec!["danbooru".into(), "safebooru".into()];
        state.remaining = state.sites.iter().filter(|site| !state.awaiting.contains_key(*site)).cloned().collect();
        state.automatic = true;
        state.pending = Some(roundtrip.clone());
        let mut restored: Queue =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        assert_eq!(restored.remaining.front().unwrap(), "danbooru");
        assert!(restored.pending.as_ref().unwrap().published(&manifest));
        restored.recover_pending();
        assert_eq!(restored.remaining.front().unwrap(), "safebooru");
        assert!(restored.awaiting["danbooru"].published(&manifest));
        // Upload the second site before the first is published, then reload
        // the profile. A later confirmation must not remove the other receipt.
        let mut next = roundtrip.clone();
        next.site = "safebooru".into();
        next.url = Some("draft-two".into());
        restored.record_submission(next);
        assert!(restored.remaining.is_empty());
        assert_eq!(restored.awaiting.len(), 2);
        assert_eq!(restored.phase, "Uploads finished; awaiting publication");
        let mut restored: Queue =
            serde_json::from_str(&serde_json::to_string(&restored).unwrap()).unwrap();
        assert_eq!(restored.awaiting.len(), 2);
        assert!(!restored.awaiting["safebooru"].published(&manifest));
        restored.awaiting.remove("danbooru");
        finish(
            &mut restored,
            roundtrip.site,
            2,
            "Published and verified",
            None,
        );
        assert!(restored.remaining.is_empty());
        assert!(restored.awaiting.contains_key("safebooru"));
        assert!(restored.automatic);
        assert_eq!(restored.results["danbooru"].posts, 2);

        let failed = SiteResult {
            failed: true,
            ..last
        };
        assert!(!due(Some(&failed), 2_000_000, 100 + WEEK - 1));
        assert!(due(Some(&failed), 2_000_000, 100 + WEEK));
    }
}
