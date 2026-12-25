//! Tauri IPC commands. Thin wrappers over `Core`.

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tauri::State;

use crate::core::{
    AccountInfo, BlacklistEntry, Core, CreatorStats, FavoriteCreator, FavoritesStatus, IndexStatus,
    LibraryCreator, LibraryPost, LocalFile, ManagedCreator, PostDownloadState, Subscription,
};
use crate::download::{self, DownloadRow, QueueSummary};
use crate::error::Result;
use crate::settings::Settings;
use crate::sites::{Creator, CreatorQuery, Page, Post, PostQuery, SiteId, SiteInfo};
use crate::{sync, thumbs};

type S<'a> = State<'a, Arc<Core>>;

fn site(s: &str) -> Result<SiteId> {
    SiteId::parse(s)
}

#[tauri::command]
pub fn get_sites(core: S<'_>) -> Vec<SiteInfo> {
    core.site_infos()
}

#[tauri::command]
pub fn get_settings(core: S<'_>) -> Settings {
    core.settings().without_hydrus_secrets().without_booru_secrets().without_proxy_secrets()
}

#[tauri::command]
pub async fn save_settings(core: S<'_>, settings: Settings) -> Result<Settings> {
    core.validate_replacement_booru_keys(&settings).await?;
    let old = core.settings().hydrus;
    for client in &settings.hydrus.clients {
        let Some(previous) = old.clients.iter().find(|c| c.id == client.id) else { continue };
        if client.clear_access_key || previous.access_key.is_empty() { continue; }
        let replacement = client.access_key.trim();
        let changed_key = !replacement.is_empty() && replacement != previous.access_key;
        let changed_url = crate::hydrus::normalize_url(&client.url) != previous.url;
        if changed_url && replacement.is_empty() {
            return Err(crate::error::Error::other("Enter the Hydrus access key again when changing its address."));
        }
        if changed_key || changed_url {
            let mut candidate = client.clone();
            candidate.access_key = replacement.to_string();
            let status = crate::hydrus::test(core.inner(), candidate).await?;
            if !matches!(status.state.as_str(), "online" | "busy") {
                return Err(crate::error::Error::other("Hydrus did not verify the replacement key. The saved key was kept."));
            }
        }
    }
    let old_proxy = core.settings().proxy;
    if settings.proxy.mode == "manual" && !settings.proxy.clear_password
        && !old_proxy.password.is_empty() && !settings.proxy.password.is_empty()
        && settings.proxy != old_proxy
    {
        let mut candidate = settings.proxy.clone();
        candidate.bypass.clear();
        check_proxy(&core, candidate).await.map_err(|_| {
            crate::error::Error::other("Could not verify the replacement proxy password. The saved password was kept.")
        })?;
    }
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.update_settings(settings).map(|s| s.without_hydrus_secrets().without_booru_secrets().without_proxy_secrets()))
        .await
        .map_err(|_| crate::error::Error::other("Could not save settings."))?
}

#[tauri::command]
pub fn network_status(core: S<'_>) -> crate::http::NetworkPrefs {
    core.http.network_prefs()
}

#[tauri::command]
pub async fn set_network_status(
    app: tauri::AppHandle<crate::core::Rt>,
    core: S<'_>,
    paused: Option<bool>,
    allow_local_hydrus: Option<bool>,
) -> Result<crate::http::NetworkPrefs> {
    let _change = core.http.network_change.lock().await;
    let wanted = core.http.prepare_network_prefs(paused, allow_local_hydrus);
    let prefs = core.http.network_prefs();
    let mut closed = Ok(());
    if prefs.paused {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let handle = app.clone();
        closed = match app.run_on_main_thread(move || {
            let _ = tx.send(crate::booru_check::close_for_network_pause(&handle));
        }) {
            Ok(()) => rx.await.map_err(|e| crate::error::Error::other(e.to_string())).and_then(|r| r),
            Err(e) => Err(crate::error::Error::other(e.to_string())),
        };
        core.http.network.wait_for_idle().await;
        if !prefs.allow_local_hydrus {
            core.http.local_hydrus_network.wait_for_idle().await;
        }
    }
    // Save off the IPC thread after the pause has taken effect. Reporting the
    // session-only pause does not claim it will survive the next restart.
    let http = core.http.clone();
    let saved = tauri::async_runtime::spawn_blocking(move || http.persist_network_prefs(wanted))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?;
    closed?;
    if let Err(e) = saved {
        let state = if prefs.paused { "Network stays paused for this session." } else { "Network remains on." };
        return Err(crate::error::Error::other(format!("Could not save network settings. {state} {e}")));
    }
    if !wanted.paused {
        core.dl_wake.notify_one();
        crate::logins::wake_pending();
    }
    Ok(core.http.network_prefs())
}

// ---- browsing ----------------------------------------------------------------

#[tauri::command]
pub async fn search_creators(
    core: S<'_>,
    site_id: String,
    query: CreatorQuery,
) -> Result<Page<Creator>> {
    core.inner().search_creators(site(&site_id)?, query).await
}

#[tauri::command]
pub async fn get_creator(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<Creator> {
    core.creator(site(&site_id)?, &service, &creator_id).await
}

#[tauri::command]
pub async fn get_creator_posts(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    query: PostQuery,
) -> Result<Page<Post>> {
    core.creator_posts(
        site(&site_id)?,
        &service,
        &creator_id,
        &query,
        Some(Duration::from_secs(120)),
    )
    .await
}

/// A post as all of the creator's sites have it, merged.
#[tauri::command]
pub async fn get_merged_post(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
    force: Option<bool>,
) -> Result<crate::allsites::MergedPostDetail> {
    core.inner().merged_post(site(&site_id)?, &service, &creator_id, &post_id, force.unwrap_or(false))
        .await
}

/// Download a post from every site that has it, each file once.
#[tauri::command]
pub async fn download_merged_post(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
    extract_archives: Option<bool>,
) -> Result<usize> {
    core.download_merged_post(site(&site_id)?, &service, &creator_id, &post_id, extract_archives.unwrap_or(false))
        .await
}

/// One creator's posts from all of its copies on the enabled sites,
/// merged (each post once, from the first site in the user's order).
#[tauri::command]
pub async fn get_merged_creator_posts(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    query: PostQuery,
    cursor: Option<crate::allsites::FeedCursor>,
) -> Result<crate::allsites::MergedPostPage> {
    core.merged_creator_posts(site(&site_id)?, &service, &creator_id, &query, cursor)
        .await
}

/// The creator's copies on the enabled sites, in the user's site order.
#[tauri::command]
pub async fn creator_copies(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<Vec<(crate::sites::SiteId, String)>> {
    Ok(core.creator_copies(site(&site_id)?, &service, &creator_id))
}

#[tauri::command]
pub async fn get_posts(core: S<'_>, site_id: String, query: PostQuery) -> Result<Page<Post>> {
    core.posts(site(&site_id)?, &query).await
}

/// Creators of every active site, one entry per creator.
#[tauri::command]
pub async fn search_all_creators(
    core: S<'_>,
    query: CreatorQuery,
) -> Result<Page<crate::allsites::MergedCreator>> {
    core.inner().search_all_creators(query).await
}

/// The post feeds of every active site, merged newest first.
#[tauri::command]
pub async fn get_all_posts(
    core: S<'_>,
    query: PostQuery,
    cursor: Option<crate::allsites::FeedCursor>,
) -> Result<crate::allsites::MergedPostPage> {
    core.inner().all_posts(&query, cursor).await
}

#[tauri::command]
pub async fn get_post(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
    force: Option<bool>,
) -> Result<Post> {
    // A stored post opens from what's saved of it (and is checked with the
    // site in the background once a week); `force` asks the site now.
    core.inner()
        .post_cached_first(site(&site_id)?, &service, &creator_id, &post_id, false, force.unwrap_or(false))
        .await
}

#[tauri::command]
pub async fn get_post_download_states(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_ids: Vec<String>,
) -> Result<Vec<PostDownloadState>> {
    let site = site(&site_id)?;
    blocking(core, move |c| c.post_download_states(site, &service, &creator_id, &post_ids)).await
}

#[tauri::command]
pub async fn browse_file_index(core: S<'_>, posts: Vec<crate::browse_files::BrowseFilePost>) -> Result<Vec<crate::browse_files::BrowseFileIndex>> {
    blocking(core, move |core| core.browse_file_index(&posts)).await
}

#[tauri::command]
pub async fn creator_post_files(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_ids: Vec<String>,
    merged: bool,
) -> Result<std::collections::HashMap<String, crate::creator_post_files::CreatorPostFiles>> {
    let core = core.inner().clone();
    let site = site(&site_id)?;
    tauri::async_runtime::spawn_blocking(move || core.creator_post_files(site, &service, &creator_id, &post_ids, merged))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn get_local_files(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
) -> Result<Vec<LocalFile>> {
    let site = site(&site_id)?;
    blocking(core, move |c| c.local_files(site, &service, &creator_id, &post_id)).await
}

/// Open a finished download in the system's default app.
#[tauri::command]
pub async fn creator_filter(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<Vec<FileRule>> {
    core.creator_filter(site(&site_id)?, &service, &creator_id)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn filter_preview(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    rules: Vec<FileRule>,
    gifs: bool,
    redgifs: bool,
) -> Result<crate::filters::FilterPreview> {
    let core = core.inner().clone();
    let site = site(&site_id)?;
    // Scanning a big creator's posts takes a moment: off the async threads.
    tauri::async_runtime::spawn_blocking(move || {
        core.filter_preview(site, &service, &creator_id, &rules, gifs, redgifs)
    })
    .await
    .map_err(|e| crate::error::Error::other(e.to_string()))?
}

/// Broken posts reported to their sites, newest first.
#[tauri::command]
pub async fn post_reports(core: S<'_>) -> Result<Vec<crate::reports::Report>> {
    core.reports(200)
}

/// Send failed reports again.
#[tauri::command]
pub async fn retry_post_reports(core: S<'_>) -> Result<()> {
    core.retry_reports()
}

/// The site a creator's files come from first (None: the site order).
#[tauri::command]
pub async fn preferred_site(core: S<'_>, site_id: String, service: String, creator_id: String) -> Result<Option<SiteId>> {
    Ok(core.preferred_site(site(&site_id)?, &service, &creator_id))
}

#[tauri::command]
pub async fn set_preferred_site(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    preferred: Option<String>,
) -> Result<()> {
    let p = preferred.as_deref().map(site).transpose()?;
    core.set_preferred_site(site(&site_id)?, &service, &creator_id, p)
}

/// Tag rules: the creator's lines, or with no creator the global ones.
#[tauri::command]
pub async fn tag_lines(
    core: S<'_>,
    site_id: Option<String>,
    service: Option<String>,
    creator_id: Option<String>,
) -> Result<Vec<crate::autotags::TagLine>> {
    match (site_id, service, creator_id) {
        (Some(s), Some(sv), Some(id)) => core.creator_tag_lines(site(&s)?, &sv, &id),
        _ => core.global_tag_lines(),
    }
}

#[tauri::command]
pub async fn set_tag_lines(
    core: S<'_>,
    site_id: Option<String>,
    service: Option<String>,
    creator_id: Option<String>,
    lines: Vec<crate::autotags::TagLine>,
) -> Result<usize> {
    let core = core.inner().clone();
    let who = match (site_id, service, creator_id) {
        (Some(s), Some(sv), Some(id)) => Some((site(&s)?, sv, id)),
        _ => None,
    };
    // Every stored post may be tagged again: off the async threads.
    tauri::async_runtime::spawn_blocking(move || {
        core.set_tag_lines(who.as_ref().map(|(s, sv, id)| (*s, sv.as_str(), id.as_str())), &lines)
    })
    .await
    .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn tag_preview(
    core: S<'_>,
    site_id: Option<String>,
    service: Option<String>,
    creator_id: Option<String>,
    lines: Vec<crate::autotags::TagLine>,
    only: Option<usize>,
) -> Result<crate::autotags::TagPreview> {
    let core = core.inner().clone();
    let who = match (site_id, service, creator_id) {
        (Some(s), Some(sv), Some(id)) => Some((site(&s)?, sv, id)),
        _ => None,
    };
    tauri::async_runtime::spawn_blocking(move || {
        core.tag_preview(who.as_ref().map(|(s, sv, id)| (*s, sv.as_str(), id.as_str())), &lines, only)
    })
    .await
    .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn set_creator_filter(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    rules: Vec<FileRule>,
) -> Result<crate::filters::FilterResult> {
    let r = core.set_creator_filter(site(&site_id)?, &service, &creator_id, &rules)?;
    core.dl_wake.notify_one();
    Ok(r)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn delete_filtered_files(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    rules: Vec<FileRule>,
    gifs: bool,
    redgifs: bool,
) -> Result<crate::filters::FilterResult> {
    core.delete_filtered_files(site(&site_id)?, &service, &creator_id, &rules, gifs, redgifs)
}

use crate::filters::FileRule;

// ---- versions of a post (tiers, qualities) -----------------------------------------

use crate::versions::{CheckResult, Suggestion, VersionPreview, VersionResult, VersionRule};

/// Runs `f` off the async threads (it reads many stored posts).
async fn blocking<T: Send + 'static>(
    core: S<'_>,
    f: impl FnOnce(&Core) -> Result<T> + Send + 'static,
) -> Result<T> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || f(&core))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn version_rule(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<Option<VersionRule>> {
    core.version_rule(site(&site_id)?, &service, &creator_id)
}

#[tauri::command]
pub async fn set_version_rule(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    rule: Option<VersionRule>,
) -> Result<VersionResult> {
    let s = site(&site_id)?;
    let wake = core.inner().clone();
    let r = blocking(core, move |c| c.set_version_rule(s, &service, &creator_id, rule.as_ref())).await?;
    wake.dl_wake.notify_one();
    Ok(r)
}

#[tauri::command]
pub async fn version_preview(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    rule: VersionRule,
) -> Result<VersionPreview> {
    let s = site(&site_id)?;
    blocking(core, move |c| c.version_preview(s, &service, &creator_id, &rule)).await
}

#[tauri::command]
pub async fn delete_lower_versions(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<VersionResult> {
    let s = site(&site_id)?;
    blocking(core, move |c| c.delete_lower_versions(s, &service, &creator_id)).await
}

#[tauri::command]
pub async fn lower_versions(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_ids: Vec<String>,
) -> Result<Vec<crate::versions::LowerVersion>> {
    let s = site(&site_id)?;
    blocking(core, move |c| c.lower_versions_among(s, &service, &creator_id, &post_ids)).await
}

#[tauri::command]
pub async fn version_playback_fallback(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
) -> Result<Option<crate::versions::PlaybackFallback>> {
    let s = site(&site_id)?;
    blocking(core, move |c| {
        c.version_playback_fallback(s, &service, &creator_id, &post_id)
    })
    .await
}

#[tauri::command]
pub async fn version_suggestion(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<Option<Suggestion>> {
    let s = site(&site_id)?;
    blocking(core, move |c| c.version_suggestion(s, &service, &creator_id)).await
}

#[tauri::command]
pub async fn version_candidates(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<Vec<Suggestion>> {
    let s = site(&site_id)?;
    blocking(core, move |c| c.version_candidates(s, &service, &creator_id)).await
}

#[tauri::command]
pub async fn version_suggestions(core: S<'_>) -> Result<Vec<Suggestion>> {
    blocking(core, |c| c.version_suggestions()).await
}

#[tauri::command]
pub async fn locked_link_posts(core: S<'_>) -> Result<Vec<crate::locked_links::LockedPost>> {
    blocking(core, |c| c.locked_link_posts()).await
}

#[tauri::command]
pub async fn check_version_suggestions(core: S<'_>) -> Result<CheckResult> {
    blocking(core, |c| c.check_version_suggestions()).await
}

#[tauri::command]
pub async fn dismiss_version_suggestion(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<()> {
    core.dismiss_version_suggestion(site(&site_id)?, &service, &creator_id)
}

#[tauri::command]
pub async fn delete_library_file(core: S<'_>, id: i64, blacklist: Option<bool>) -> Result<String> {
    blocking(core, move |core| match blacklist {
        Some(false) => core.delete_library_copy(id),
        Some(true) => core.delete_viewer_file(id),
        None => core.delete_library_file(id),
    }).await
}

#[tauri::command]
pub async fn block_viewer_attachment(core: S<'_>, site_id: String, service: String, creator_id: String,
    post_id: String, url: String, merged: bool) -> Result<()> {
    let source = site(&site_id)?;
    blocking(core, move |core| core.block_viewer_attachment(source, &service, &creator_id, &post_id, &url, merged)).await
}

#[tauri::command]
pub async fn undelete_file(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
    url: String,
) -> Result<()> {
    core.undelete_file(site(&site_id)?, &service, &creator_id, &post_id, &url)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn block_file(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
    url: String,
    name: String,
    sha256: Option<String>,
) -> Result<()> {
    core.block_file(site(&site_id)?, &service, &creator_id, &post_id, &url, &name, sha256)
}

#[tauri::command]
pub async fn unblock_file(core: S<'_>, sha256: String) -> Result<()> {
    core.unblock_file(&sha256)
}

#[tauri::command]
pub async fn block_post(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
    title: String,
) -> Result<()> {
    core.block_post(site(&site_id)?, &service, &creator_id, &post_id, &title)
}

#[tauri::command]
pub async fn unblock_post(core: S<'_>, service: String, post_id: String) -> Result<()> {
    core.unblock_post(&service, &post_id)
}

#[tauri::command]
pub async fn list_blocks(core: S<'_>) -> Result<crate::blocks::Blocks> {
    core.blocks()
}

#[tauri::command]
pub async fn open_local_file(app: tauri::AppHandle<crate::core::Rt>, core: S<'_>, id: i64) -> Result<()> {
    use tauri_plugin_opener::OpenerExt;
    let core = core.inner().clone();
    let dest = tauri::async_runtime::spawn_blocking(move || -> Result<_> {
        let dest = crate::media::dest_for_id(&core, id).ok_or(crate::error::Error::NotFound)?;
        crate::safe_open::validate_attachment(std::path::Path::new(&dest))?;
        Ok(dest)
    })
    .await
    .map_err(|e| crate::error::Error::other(e.to_string()))??;
    app.opener()
        .open_path(dest, None::<&str>)
        .map_err(|e| crate::error::Error::other(e.to_string()))
}

/// Begin a copy-only native drag for an existing downloaded library file.
#[tauri::command]
pub async fn drag_library_file(app: tauri::AppHandle<crate::core::Rt>, core: S<'_>, id: i64) -> Result<()> {
    drag_library_files(app, core, vec![id], None).await
}

/// Begin one copy-only native drag for a selection of existing library files.
#[tauri::command]
pub async fn drag_library_files(
    app: tauri::AppHandle<crate::core::Rt>,
    core: S<'_>,
    ids: Vec<i64>,
    max_bytes: Option<u64>,
) -> Result<()> {
    #[cfg(windows)]
    {
        use crate::error::Error;
        if ids.is_empty() || ids.len() > 500 {
            return Err(Error::other("Select between 1 and 500 files to drag"));
        }
        let core = core.inner().clone();
        let paths = tauri::async_runtime::spawn_blocking(move || -> Result<Vec<std::path::PathBuf>> {
            let mut seen = std::collections::HashSet::new();
            let mut paths = Vec::new();
            for id in ids.into_iter().filter(|id| seen.insert(*id)) {
                let dest = crate::media::dest_for_id(&core, id).ok_or(Error::NotFound)?;
                let path = std::path::absolute(dest)?;
                let info = std::fs::metadata(&path)?;
                if !info.is_file() {
                    return Err(Error::NotFound);
                }
                if max_bytes.is_some_and(|limit| info.len() > limit) {
                    return Err(Error::other("A selected file exceeds the per-file size limit"));
                }
                paths.push(path);
            }
            Ok(paths)
        })
        .await
        .map_err(|e| Error::other(e.to_string()))??;
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.run_on_main_thread(move || {
            let _ = tx.send(crate::outbound_drag::copy_files(&paths).map_err(|e| Error::other(e.to_string())));
        })
        .map_err(|e| Error::other(e.to_string()))?;
        rx.await.map_err(|e| Error::other(e.to_string()))?
    }
    #[cfg(not(windows))]
    {
        let _ = (app, core, ids, max_bytes);
        Err(crate::error::Error::other("File dragging is available on Windows only"))
    }
}

/// The files an archive was extracted into, read from disk.
#[tauri::command]
pub async fn list_extracted(core: S<'_>, id: i64) -> Result<crate::archives::ExtractedListing> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::archives::list_extracted(&core, id))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn remove_extracted_member(core: S<'_>, id: i64, rel: String, blacklist: bool) -> Result<()> {
    blocking(core, move |core| crate::archives::remove_member(core, id, &rel, blacklist)).await
}

#[tauri::command]
pub async fn extracted_file_details(core: S<'_>, id: i64, rel: String) -> Result<crate::archives::ExtractedDetails> {
    blocking(core, move |core| crate::archives::extracted_details(core, id, &rel)).await
}

#[tauri::command]
pub async fn extracted_video_still(core: S<'_>, id: i64, rel: String, key: Option<String>, frame: Option<String>) -> Result<Option<crate::media::VideoStillStatus>> {
    blocking(core, move |core| crate::media::extracted_video_still(core, id, &rel, key.as_deref(), frame.as_deref())).await
}

/// Open the folder an archive was extracted into.
#[tauri::command]
pub async fn open_extracted_folder(
    app: tauri::AppHandle<crate::core::Rt>,
    core: S<'_>,
    id: i64,
) -> Result<()> {
    use tauri_plugin_opener::OpenerExt;
    let dir = crate::media::extracted_folder_of(&core, id).ok_or(crate::error::Error::NotFound)?;
    app.opener()
        .open_path(dir.to_string_lossy(), None::<&str>)
        .map_err(|e| crate::error::Error::other(e.to_string()))
}

#[tauri::command]
pub async fn creator_prefs(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<crate::core::CreatorPrefs> {
    core.creator_prefs(site(&site_id)?, &service, &creator_id)
}

#[tauri::command]
pub async fn set_creator_prefs(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    prefs: crate::core::CreatorPrefs,
) -> Result<()> {
    core.set_creator_prefs(site(&site_id)?, &service, &creator_id, &prefs)
}

/// The site's icon URL (load it through the thumb cache).
#[tauri::command]
pub async fn site_icon(core: S<'_>, site_id: String) -> Result<Option<String>> {
    core.site_icon(site(&site_id)?).await
}

/// A picture for an external file without a thumbnail (data: URL), if the host has one.
#[tauri::command]
pub async fn external_media(core: S<'_>, url: String) -> Result<Option<String>> {
    if crate::external::detect(&url) != Some(crate::external::Host::Redgifs) {
        return Ok(None);
    }
    crate::external::redgifs_media(&core.http, &url)
        .await
        .map(Some)
}

#[tauri::command]
pub async fn external_picture(core: S<'_>, url: String) -> Result<Option<String>> {
    core.external_picture(&url).await
}

/// Open the folder holding a downloaded file (its post's folder).
#[tauri::command]
pub async fn open_local_folder(
    app: tauri::AppHandle<crate::core::Rt>,
    core: S<'_>,
    id: i64,
) -> Result<()> {
    use tauri_plugin_opener::OpenerExt;
    let dest = crate::media::library_path(&core, id).ok_or(crate::error::Error::NotFound)?;
    let dir = std::path::Path::new(&dest)
        .parent()
        .ok_or(crate::error::Error::NotFound)?;
    app.opener()
        .open_path(dir.to_string_lossy(), None::<&str>)
        .map_err(|e| crate::error::Error::other(e.to_string()))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageInfo {
    #[serde(flatten)]
    dirs: crate::storage::Dirs,
    /// Absolute download folder after resolving a relative setting.
    download_root: String,
}

#[tauri::command]
pub fn storage_info(core: S<'_>) -> StorageInfo {
    let root = core.settings().download_root;
    StorageInfo {
        download_root: crate::storage::absolute_root(&core.dirs, &root)
            .to_string_lossy()
            .into_owned(),
        dirs: core.dirs.clone(),
    }
}

/// How full the drive of the download folder (or of `path`, a folder the
/// user is about to choose) is.
#[tauri::command]
pub async fn disk_usage(core: S<'_>, path: Option<String>) -> Result<crate::relocate::DiskUsage> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let root = path
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| core.settings().download_root);
        let abs = crate::storage::absolute_root(&core.dirs, root.trim());
        crate::relocate::disk_usage(&core, &abs)
    })
    .await
    .map_err(|e| crate::error::Error::other(e.to_string()))?
}

/// Switch to another download folder, moving the downloads there first
/// when asked.
#[tauri::command]
pub async fn change_download_root(
    core: S<'_>,
    path: String,
    move_files: bool,
) -> Result<crate::relocate::MoveProgress> {
    crate::relocate::change_root(core.inner().clone(), path, move_files).await
}

/// Move what's downloaded into a new folder pattern, then use it for new
/// downloads.
#[tauri::command]
pub async fn relayout_library(
    core: S<'_>,
    creator_template: String,
    post_template: String,
    file_template: String,
    again: Option<bool>,
) -> Result<crate::relocate::MoveProgress> {
    crate::relayout::relayout_with(
        core.inner().clone(),
        crate::relayout::Pattern {
            creator: creator_template,
            post: post_template,
            file: file_template,
        },
        again.unwrap_or(false),
    )
    .await
}

/// Every Hydrus client's status, in the order of the settings.
#[tauri::command]
pub fn hydrus_status(core: S<'_>) -> Vec<crate::hydrus::HydrusStatus> {
    core.hydrus.statuses(&core.settings().hydrus)
}

/// Check a Hydrus client now (Settings → Test connection), saved or not.
#[tauri::command]
pub async fn hydrus_test(
    core: S<'_>,
    mut client: crate::hydrus::HydrusClient,
) -> Result<crate::hydrus::HydrusStatus> {
    if client.clear_access_key {
        client.access_key.clear();
    } else if client.access_key.trim().is_empty() {
        let settings = core.settings();
        if let Some(saved) = settings.hydrus.clients.iter().find(|c| c.id == client.id
            && c.url == crate::hydrus::normalize_url(&client.url)) {
            client.access_key = saved.access_key.clone();
        }
    }
    client.has_access_key = false;
    client.clear_access_key = false;
    crate::hydrus::test(core.inner(), client).await
}

/// Ask a Hydrus client for an access key with the permissions StashDDL
/// needs; the user allows it in Hydrus's "add from api request" window.
#[tauri::command]
pub async fn hydrus_request_access(core: S<'_>, url: String, name: String) -> Result<String> {
    let c = crate::hydrus::HydrusClient {
        url,
        name: name.clone(),
        ..Default::default()
    };
    let label = if name.trim().is_empty() {
        "StashDDL".to_string()
    } else {
        format!("StashDDL ({})", name.trim())
    };
    crate::hydrus::Api::for_core(&core, &c)?.request_access(&label).await
}

/// Rebuild a Hydrus client's map of storage folders. Returns `(folders,
/// unreachable)`.
#[tauri::command]
pub async fn hydrus_rebuild_folders(core: S<'_>, id: String) -> Result<(i64, i64)> {
    let c = core
        .settings()
        .hydrus
        .clients
        .into_iter()
        .find(|c| c.id == id)
        .ok_or_else(|| crate::error::Error::Other("No such Hydrus client (save first)".into()))?;
    crate::hydrus_store::rebuild(core.inner(), &c).await
}

/// Send everything to a Hydrus client again (files it lacks, and all tags,
/// URLs and notes), e.g. after fixing something in Hydrus.
#[tauri::command]
pub async fn hydrus_resend(core: S<'_>, id: String) -> Result<()> {
    core.db
        .conn()?
        .execute("DELETE FROM hydrus_sync WHERE client_id = ?1", [&id])?;
    core.hydrus.push_wake.notify_one();
    Ok(())
}

/// Creators' and posts' own Hydrus clients.
#[tauri::command]
pub async fn hydrus_picks(core: S<'_>) -> Result<Vec<crate::hydrus_push::TargetPick>> {
    crate::hydrus_push::picks(&core)
}

/// Save the creator siblings (every My creators row's ids and names ->
/// one `creator:` name) as a .txt for Hydrus's sibling import. Returns
/// how many pairs.
#[tauri::command]
pub async fn hydrus_export_siblings(core: S<'_>, path: String) -> Result<usize> {
    let pairs = crate::hydrus_push::creator_siblings(&core)?;
    std::fs::write(&path, crate::hydrus_push::siblings_txt(&pairs))?;
    Ok(pairs.len())
}

/// The kinds of tag StashDDL sends to Hydrus.
#[tauri::command]
pub async fn hydrus_tag_kinds() -> &'static [crate::hydrus::TagKind] {
    crate::hydrus::TAG_KINDS
}

/// A creator's own tag options for Hydrus.
#[tauri::command]
pub fn hydrus_creator_tags(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> crate::hydrus_push::CreatorTags {
    crate::hydrus_push::creator_tags(&core, &site_id, &service, &creator_id)
}

/// Save a creator's own tag options (on every linked site).
#[tauri::command]
pub async fn hydrus_set_creator_tags(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    tags: crate::hydrus_push::CreatorTags,
) -> Result<()> {
    crate::hydrus_push::set_creator_tags(&core, site(&site_id)?, &service, &creator_id, tags)
}

/// Set a creator's own Hydrus clients (on every linked site); `None`
/// goes back to the site's or the default.
#[tauri::command]
pub async fn hydrus_set_creator_clients(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    clients: Option<Vec<String>>,
) -> Result<()> {
    crate::hydrus_push::set_creator_pick(&core, site(&site_id)?, &service, &creator_id, clients)
}

/// Set one post's own Hydrus clients; `None` goes back to the creator's.
#[tauri::command]
pub async fn hydrus_set_post_clients(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
    clients: Option<Vec<String>>,
) -> Result<()> {
    crate::hydrus_push::set_post_pick(
        &core,
        site(&site_id)?,
        &service,
        &creator_id,
        &post_id,
        clients,
    )
}

/// Where each creator's files go, and how far each client is.
#[tauri::command]
pub async fn hydrus_creator_overview(
    core: S<'_>,
) -> Result<Vec<crate::hydrus_push::CreatorHydrus>> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::hydrus_push::creator_overview(&core))
        .await
        .map_err(|e| crate::error::Error::Other(e.to_string()))?
}

/// The dry run for "import then clean up": what would be deleted now.
#[tauri::command]
pub async fn hydrus_cleanup_preview(core: S<'_>) -> Result<crate::hydrus_cleanup::CleanupPlan> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::hydrus_cleanup::preview(&core))
        .await
        .map_err(|e| crate::error::Error::Other(e.to_string()))?
}

/// Delete StashDDL's copies of files Hydrus has, now.
#[tauri::command]
pub async fn hydrus_cleanup_run(core: S<'_>) -> Result<crate::hydrus_cleanup::CleanupResult> {
    let core = core.inner().clone();
    let r = crate::hydrus_cleanup::run(&core).await?;
    if r.files > 0 {
        use tauri::Emitter;
        let _ = core.app.emit("downloads-changed", ());
    }
    Ok(r)
}

/// Look up every file's state in a client again (deleted or imported in
/// Hydrus since), a batch at a time.
#[tauri::command]
pub async fn hydrus_recheck_files(core: S<'_>, id: String) -> Result<()> {
    core.db.conn()?.execute(
        "UPDATE hydrus_files SET checked_at = 0 WHERE client_id = ?1",
        [&id],
    )?;
    core.hydrus.push_wake.notify_one();
    Ok(())
}

/// Look up the files of cached posts that aren't downloaded (by hash, else
/// URL) and record the ones Hydrus has.
#[tauri::command]
pub async fn hydrus_find_files(
    core: S<'_>,
    id: String,
) -> Result<crate::hydrus_push::FoundInHydrus> {
    let core = core.inner().clone();
    let r = crate::hydrus_push::find_in_hydrus(&core, &id).await?;
    if r.found > 0 {
        use tauri::Emitter;
        let _ = core.app.emit("downloads-changed", ());
    }
    Ok(r)
}

/// Check every Hydrus client again now.
#[tauri::command]
pub fn hydrus_recheck(core: S<'_>) {
    core.hydrus.recheck();
}

/// Try a proxy setting (before saving it): reach the first enabled site
/// through it.
#[tauri::command]
pub async fn test_proxy(core: S<'_>, proxy: crate::settings::ProxySettings) -> Result<String> {
    check_proxy(&core, proxy).await
}

async fn check_proxy(core: &Core, mut proxy: crate::settings::ProxySettings) -> Result<String> {
    proxy.prepare_password(&core.settings().proxy)?;
    let client = crate::proxy::apply(reqwest::Client::builder(), &proxy)?
        .user_agent(crate::http::USER_AGENT)
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let s = core.settings();
    let site = s
        .ordered_sites()
        .into_iter()
        .find(|x| s.site_enabled(*x))
        .unwrap_or(crate::sites::SiteId::Kemono);
    let url = core.http.base(site);
    let t = std::time::Instant::now();
    let r = core.http.send(client.get(&url)).await?;
    if r.status() == reqwest::StatusCode::PROXY_AUTHENTICATION_REQUIRED {
        return Err(crate::error::Error::other("The proxy rejected the login."));
    }
    Ok(format!(
        "{} answered {} in {} ms",
        core.http.host(site),
        r.status().as_u16(),
        t.elapsed().as_millis()
    ))
}

/// Copy the database to the other storage mode and restart the app.
#[tauri::command]
pub async fn set_portable(
    app: tauri::AppHandle<crate::core::Rt>,
    core: S<'_>,
    portable: bool,
) -> Result<()> {
    // Keep downloads pointing at the same folder: relative paths only make
    // sense in portable mode (relative to the app folder).
    let mut s = core.settings();
    let abs = crate::storage::absolute_root(&core.dirs, &s.download_root);
    s.download_root = match abs.strip_prefix(&core.dirs.app_dir) {
        Ok(rel) if portable && !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
        _ => abs.to_string_lossy().into_owned(),
    };
    s.save(&core.db)?;
    crate::storage::switch_mode(&core.dirs, &core.db, portable)?;
    log::info!("storage mode switched (portable = {portable}), restarting");
    app.restart();
}

/// Base URL for local playback: `<base>/<download id>`.
#[tauri::command]
pub fn media_base(core: S<'_>) -> Vec<String> {
    core.media_base.get().cloned().unwrap_or_default()
}

#[tauri::command]
pub async fn library_video_still(core: S<'_>, id: i64, key: Option<String>, frame: Option<String>) -> Result<Option<crate::media::VideoStillStatus>> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::media::library_video_still(&core, id, key.as_deref(), frame.as_deref()))
        .await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn library_thumbnail_migration(core: S<'_>, choice: Option<bool>) -> Result<crate::media::ThumbnailMigration> {
    blocking(core, move |core| crate::media::library_thumbnail_migration(core, choice)).await
}

#[tauri::command]
pub async fn get_index_status(core: S<'_>) -> Result<Vec<IndexStatus>> {
    blocking(core, Core::index_status).await
}

#[tauri::command]
pub async fn refresh_index(core: S<'_>, site_id: String) -> Result<usize> {
    core.refresh_index(site(&site_id)?).await
}

// ---- downloads -----------------------------------------------------------------

#[tauri::command]
pub async fn download_post(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
    extract_archives: Option<bool>,
) -> Result<usize> {
    if extract_archives.unwrap_or(false) {
        return core.download_post_mode(site(&site_id)?, &service, &creator_id, &post_id, true).await;
    }
    core.download_post(site(&site_id)?, &service, &creator_id, &post_id)
        .await
}

/// Only current queue identities; unlike file details, this does not touch the download drive.
#[tauri::command]
pub async fn post_queued_files(
    core: S<'_>,
    service: String,
    post_id: String,
) -> Result<Vec<(String, Option<String>)>> {
    let conn = core.db.conn()?;
    let mut st = conn.prepare_cached(
        "SELECT url, sha256 FROM downloads WHERE service = ?1 AND post_id = ?2
           AND status IN ('queued', 'active', 'paused')",
    )?;
    let rows = st
        .query_map(rusqlite::params![service, post_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

#[tauri::command]
pub async fn download_post_selection(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
    all_mirrors: bool,
    urls: Vec<String>,
    extract_after: Option<bool>,
) -> Result<usize> {
    let site = site(&site_id)?;
    if extract_after.unwrap_or(false) {
        core.download_post_selection_mode(site, &service, &creator_id, &post_id, all_mirrors, urls, true)
    } else {
        core.download_post_selection(site, &service, &creator_id, &post_id, all_mirrors, urls)
    }
}

#[tauri::command]
pub async fn download_creator(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<()> {
    core.inner()
        .download_creator(site(&site_id)?, service, creator_id)
}

#[tauri::command]
pub async fn list_downloads(
    core: S<'_>,
    status: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
) -> Result<Vec<DownloadRow>> {
    blocking(core, move |c| download::list(
        c, status.as_deref(), limit.unwrap_or(200).min(2000), offset.unwrap_or(0),
    )).await
}

#[tauri::command]
pub async fn download_summary(core: S<'_>) -> Result<QueueSummary> {
    blocking(core, download::summary).await
}

#[tauri::command]
pub async fn download_queue_sources(core: S<'_>) -> Result<Vec<download::QueueSource>> {
    blocking(core, download::queue_sources).await
}

#[tauri::command]
pub async fn set_download_source_paused(core: S<'_>, source: String, paused: bool) -> Result<()> {
    blocking(core, move |c| download::set_source_paused(c, source, paused)).await
}

#[tauri::command]
pub async fn pause_download(core: S<'_>, id: i64) -> Result<()> {
    blocking(core, move |c| download::pause(c, id)).await
}

#[tauri::command]
pub async fn resume_download(core: S<'_>, id: i64) -> Result<()> {
    blocking(core, move |c| download::resume(c, id)).await
}

#[tauri::command]
pub async fn remove_download(core: S<'_>, id: i64, delete_file: bool) -> Result<()> {
    download::remove(&core, id, delete_file)
}

#[tauri::command]
pub async fn retry_failed_downloads(core: S<'_>) -> Result<usize> {
    download::retry_failed(&core)
}

/// scope: "finished" | "failed" | "all"
#[tauri::command]
pub async fn clear_downloads(core: S<'_>, scope: String, source: Option<String>) -> Result<usize> {
    if source.is_some() && scope != "all" {
        return Err(crate::error::Error::other("Site selection is only supported for clearing all entries"));
    }
    match scope.as_str() {
        "finished" => download::clear_finished(&core),
        "failed" => download::clear_failed(&core),
        "all" => download::clear_all(&core, source.as_deref()),
        _ => Err(crate::error::Error::other("unknown scope")),
    }
}

#[tauri::command]
pub async fn set_paused(core: S<'_>, paused: bool) -> Result<Settings> {
    let mut s = core.settings();
    s.paused = paused;
    core.update_settings(s).map(|s| s.without_hydrus_secrets().without_booru_secrets().without_proxy_secrets())
}

// ---- subscriptions ---------------------------------------------------------------

#[tauri::command]
pub async fn list_subscriptions(core: S<'_>) -> Result<Vec<Subscription>> {
    core.subscriptions()
}

#[tauri::command]
pub async fn is_subscribed(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<bool> {
    core.is_subscribed(site(&site_id)?, &service, &creator_id)
}

#[tauri::command]
pub async fn subscribe(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    backfill: bool,
    auto_download: Option<bool>,
) -> Result<()> {
    core.inner()
        .subscribe(
            site(&site_id)?,
            &service,
            &creator_id,
            backfill,
            auto_download.unwrap_or(true),
        )
        .await
}

#[tauri::command]
pub async fn unsubscribe(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<()> {
    core.unsubscribe(site(&site_id)?, &service, &creator_id)
}

#[tauri::command]
pub async fn update_subscription(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    enabled: Option<bool>,
    auto_download: Option<bool>,
) -> Result<()> {
    core.update_subscription(
        site(&site_id)?,
        &service,
        &creator_id,
        enabled,
        auto_download,
    )
}

#[tauri::command]
pub async fn sync_subscription(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<usize> {
    core.sync_subscription(site(&site_id)?, &service, &creator_id)
        .await
}

#[tauri::command]
pub fn sync_all(core: S<'_>) -> Result<()> {
    if core.http.network.is_paused() {
        return Err(crate::error::Error::NetworkPaused);
    }
    let core = core.inner().clone();
    tauri::async_runtime::spawn(async move { sync::run_due(&core, true).await });
    Ok(())
}

// ---- accounts ----------------------------------------------------------------------

#[tauri::command]
pub async fn get_accounts(core: S<'_>) -> Result<Vec<AccountInfo>> {
    core.accounts()
}

#[tauri::command]
pub async fn login(core: S<'_>, site_id: String, username: String, password: String, remember: Option<bool>) -> Result<()> {
    let site = site(&site_id)?;
    let _guard = crate::logins::lock_site(site).await;
    let username = username.trim();
    let password = crate::logins::site_password(&core.db, site, username, password)?;
    core.login(site, username, &password).await?;
    crate::logins::remember_site_account(&core.db, site, username, &password, remember)
}

#[tauri::command]
pub async fn saved_site_accounts(core: S<'_>, site_id: String) -> Result<Vec<crate::logins::SavedSiteAccount>> {
    let site = site(&site_id)?;
    let _guard = crate::logins::lock_site(site).await;
    crate::logins::saved_site_accounts(&core.db, site)
}

#[tauri::command]
pub async fn forget_site_account(core: S<'_>, site_id: String, username: String) -> Result<()> {
    let site = site(&site_id)?;
    let _guard = crate::logins::lock_site(site).await;
    crate::logins::forget_site_account(&core.db, site, &username)?;
    if crate::logins::active_site_username(&core.db, site)?.as_deref() == Some(username.as_str()) {
        core.logout(site)?;
    }
    Ok(())
}

/// Non-secret details about a remembered login for its form.
#[tauri::command]
pub async fn saved_login(core: S<'_>, kind: String, target: String) -> Result<Option<crate::logins::SavedLogin>> {
    crate::logins::get(core.inner(), &kind, &target)
}

#[tauri::command]
pub async fn legacy_credential_copies(core: S<'_>) -> Result<crate::legacy_credentials::Cleanup> {
    let db = core.db.clone();
    tauri::async_runtime::spawn_blocking(move || crate::legacy_credentials::run(&db, None))
        .await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn remove_legacy_credential_copies(core: S<'_>, target: Option<String>) -> Result<crate::legacy_credentials::Cleanup> {
    let db = core.db.clone();
    tauri::async_runtime::spawn_blocking(move || crate::legacy_credentials::run(&db, Some(target.as_deref())))
        .await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn forget_saved_login(core: S<'_>, kind: String, target: String) -> Result<()> {
    if kind == crate::logins::SITE {
        return Err(crate::error::Error::other("Choose a saved account to forget."));
    }
    crate::logins::forget(core.inner(), &kind, &target)?;
    match kind.as_str() {
        crate::logins::HOST => core.host_logout(&target).await,
        crate::logins::BOORU => {
            let mut settings = core.settings();
            if let Some(account) = settings.boorus.sites.get_mut(booru_key(&target)?.key()) {
                account.api_key.clear();
            }
            core.update_settings(settings).map(|_| ())
        }
        _ => Ok(()),
    }
}

#[tauri::command]
pub async fn host_accounts(core: S<'_>, host: Option<String>) -> Result<Vec<crate::core::HostAccountInfo>> {
    core.host_accounts(host.as_deref()).await
}

#[tauri::command]
pub async fn host_login(
    core: S<'_>,
    host: String,
    username: String,
    password: String,
    code: Option<String>,
    remember: Option<bool>,
) -> Result<()> {
    if host == crate::external::MEGA {
        let password = crate::logins::password_for(&core, crate::logins::HOST, &host, &username, password)?;
        core.host_login(&host, &username, &password, code.as_deref()).await?;
        crate::logins::after_login(core.inner(), crate::logins::HOST, &host, &username, &password, remember)
    } else {
        core.host_login(&host, &username, &password, code.as_deref()).await
    }
}

#[tauri::command]
pub async fn host_logout(core: S<'_>, host: String) -> Result<()> {
    core.host_logout(&host).await
}

#[tauri::command]
pub async fn logout(core: S<'_>, site_id: String) -> Result<()> {
    let site = site(&site_id)?;
    let _guard = crate::logins::lock_site(site).await;
    core.logout(site)
}

#[tauri::command]
pub async fn get_favorites(core: S<'_>, site_id: String) -> Result<Vec<Creator>> {
    core.favorite_creators(site(&site_id)?).await
}

#[tauri::command]
pub async fn import_favorites(core: S<'_>, site_id: String, backfill: bool) -> Result<usize> {
    core.inner()
        .import_favorites(site(&site_id)?, backfill)
        .await
}

#[tauri::command]
pub async fn set_site_favorite(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    favorite: bool,
) -> Result<()> {
    core.set_site_favorite(site(&site_id)?, &service, &creator_id, favorite)
        .await
}

// ---- cache ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheInfo {
    thumb_bytes: u64,
    thumbs_dir: String,
    library_thumbs: LibraryThumbUsage,
    /// Stored post data, and the part of it kept regardless of the limit
    /// (downloaded posts).
    post_bytes: u64,
    post_kept_bytes: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LibraryThumbUsage {
    root: String,
    library_bytes: u64,
    total: Option<u64>,
    free: Option<u64>,
}

#[tauri::command]
pub async fn cache_info(core: S<'_>) -> Result<CacheInfo> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let posts = core.post_cache_bytes()?;
        let library_thumbs = crate::media::library_thumbs_dir(&core);
        let (total, free) = crate::relocate::drive_space(&library_thumbs);
        Ok(CacheInfo {
            library_thumbs: LibraryThumbUsage {
                root: library_thumbs.to_string_lossy().into_owned(),
                library_bytes: thumbs::size_bytes(&library_thumbs),
                total,
                free,
            },
            thumb_bytes: thumbs::size_bytes(&core.thumbs_dir),
            thumbs_dir: core.thumbs_dir.to_string_lossy().into_owned(),
            post_bytes: posts.0,
            post_kept_bytes: posts.1,
        })
    })
    .await
    .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn clear_cache(core: S<'_>) -> Result<()> {
    let _ = std::fs::remove_dir_all(&core.thumbs_dir);
    std::fs::create_dir_all(&core.thumbs_dir)?;
    core.db.cache_prune(-1)?;
    Ok(())
}

// ---- blacklist & creator folders -------------------------------------------------------

#[tauri::command]
pub async fn is_blacklisted(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<bool> {
    Ok(core.is_blacklisted(site(&site_id)?, &service, &creator_id))
}

#[tauri::command]
pub async fn blacklist_add(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<()> {
    core.blacklist_add(site(&site_id)?, &service, &creator_id)
        .await
}

#[tauri::command]
pub async fn blacklist_remove(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<()> {
    core.blacklist_remove(site(&site_id)?, &service, &creator_id)
}

#[tauri::command]
pub async fn list_blacklist(core: S<'_>) -> Result<Vec<BlacklistEntry>> {
    core.blacklist_list()
}

/// The creator's download folder, or null when nothing is downloaded yet.
#[tauri::command]
pub async fn creator_folder(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<Option<String>> {
    Ok(core
        .creator_folder(site(&site_id)?, &service, &creator_id)?
        .map(|p| p.to_string_lossy().into_owned()))
}

#[tauri::command]
pub async fn open_creator_folder(
    app: tauri::AppHandle<crate::core::Rt>,
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<()> {
    use tauri_plugin_opener::OpenerExt;
    let dir = core
        .creator_folder(site(&site_id)?, &service, &creator_id)?
        .ok_or_else(|| crate::error::Error::other("nothing downloaded for this creator yet"))?;
    app.opener()
        .open_path(dir.to_string_lossy(), None::<&str>)
        .map_err(|e| crate::error::Error::other(e.to_string()))
}

// ---- updates ----------------------------------------------------------------------------

#[tauri::command]
pub fn github_token_active(core: S<'_>) -> bool {
    core.http.has_github_token()
}

#[tauri::command]
pub async fn set_github_token(core: S<'_>, token: Option<String>) -> Result<bool> {
    let http = core.http.clone();
    let active = tauri::async_runtime::spawn_blocking(move || http.set_github_token(token.as_deref()))
        .await
        .map_err(|_| crate::error::Error::other("Couldn’t update the GitHub token."))??;
    crate::ci::reset_backoff();
    Ok(active)
}

#[tauri::command]
pub async fn build_status(
    app: tauri::AppHandle<crate::core::Rt>,
    core: S<'_>,
) -> Result<crate::ci::BuildStatus> {
    let current = app.package_info().version.to_string();
    let testing = core.settings().update_channel == "testing";
    Ok(crate::ci::status(&core.http, &current, testing).await)
}

/// The boorus StashDDL knows (data/boorus.json), in its order.
#[tauri::command]
pub fn booru_sites() -> Vec<&'static crate::boorus::BooruDef> {
    crate::boorus::Booru::all().iter().map(|b| b.def()).collect()
}

/// booru.org's boards (bundled list from its Top page): name, title,
/// images, NSFW.
#[tauri::command]
pub fn booru_org_directory() -> &'static [crate::boorus::BoardInfo] {
    &crate::boorus::BOARD_DIRECTORY
}

/// A booru.org board name as typed (a name or a link), if it is one.
#[tauri::command]
pub fn booru_org_name(input: String) -> Option<String> {
    crate::boorus::board_name(&input)
}

/// Resolve the media type for a fileless Rule34.us listing, through the relay cache.
#[tauri::command]
pub async fn booru_file_name(core: S<'_>, booru: String, id: String, library_id: Option<i64>) -> Result<Option<String>> {
    Ok(crate::media::booru_file_name(&core, &booru, &id, library_id).await)
}

/// The thumbnail of a booru post whose list left its file out, read from
/// its page.
#[tauri::command]
pub async fn booru_page_thumb(core: S<'_>, booru: String, id: String) -> Result<Option<String>> {
    let b = crate::boorus::Booru::parse(&booru).ok_or(crate::error::Error::NotFound)?;
    crate::boorus::page_thumb(&core.http, b, &id).await
}

/// A booru post's page on the booru.
#[tauri::command]
pub fn booru_post_url(booru: String, id: String) -> Option<String> {
    crate::boorus::Booru::parse(&booru).map(|b| b.post_url(&id))
}

/// The test channel of this build (None for releases).
#[tauri::command]
pub fn build_channel() -> Option<&'static str> {
    crate::updates::channel()
}

#[tauri::command]
pub async fn check_update(
    app: tauri::AppHandle<crate::core::Rt>,
    core: S<'_>,
) -> Result<crate::updates::UpdateInfo> {
    let testing = core.settings().update_channel == "testing";
    crate::updates::check(&app, &core.http, core.dirs.portable, testing).await
}

/// The database backups, newest first.
#[tauri::command]
pub fn backups_list(core: S<'_>) -> Vec<crate::backup::Backup> {
    crate::backup::list(&core.dirs.data)
}

/// Save a compact or legacy-compatible SQLite copy without touching the live database.
#[tauri::command]
pub async fn export_database_copy(core: S<'_>, path: String, legacy: bool) -> Result<crate::booru_url_store::OptimizedCopy> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _work = core.update_gate.begin_work().ok_or_else(|| crate::error::Error::other("an update is waiting"))?;
        crate::booru_url_store::export_copy(&core.db, std::path::Path::new(&path), legacy, crate::backup::SavedPasswords::Omit)
    }).await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

/// Back up the database now; progress comes as `backup-progress` (0–100).
#[tauri::command]
pub async fn backup_now(app: tauri::AppHandle<crate::core::Rt>, core: S<'_>) -> Result<crate::backup::Backup> {
    crate::updates::backup_now(&app, core.inner()).await
}

/// Put a backup in place of the database: restarts the app, which restores
/// it before opening the database.
#[tauri::command]
pub fn backup_restore(app: tauri::AppHandle<crate::core::Rt>, core: S<'_>, name: String) -> Result<()> {
    if core.update_gate.busy.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(crate::error::Error::other("an update is being installed"));
    }
    crate::backup::mark_restore(&core.dirs.data, &name)?;
    log::info!("restarting to restore the database from {name}");
    app.restart();
}

/// Show the backups folder.
#[tauri::command]
pub fn backups_open_folder(core: S<'_>) -> Result<()> {
    let dir = crate::backup::dir(&core.dirs.data);
    std::fs::create_dir_all(&dir)?;
    tauri_plugin_opener::open_path(dir.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| crate::error::Error::other(e.to_string()))
}

/// A page of the releases' notes (the changelog), newest first.
#[tauri::command]
pub async fn changelog(core: S<'_>, page: u32) -> Result<Vec<crate::updates::Release>> {
    crate::updates::changelog(&core.http, page.max(1), core.dirs.portable).await
}

#[tauri::command]
pub async fn install_update(app: tauri::AppHandle<crate::core::Rt>, core: S<'_>, version: Option<String>) -> Result<()> {
    crate::updates::install(&app, core.inner(), version.as_deref()).await
}

/// While an update waits for running downloads: install right away. The
/// interrupted downloads resume after the restart.
#[tauri::command]
pub fn update_install_now(core: S<'_>) {
    core.update_gate
        .force
        .store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Skip the database backup for the active update attempt and no future one.
#[tauri::command]
pub fn update_skip_backup(core: S<'_>, attempt: u32) -> bool {
    core.update_gate.skip_backup(attempt)
}

/// While an update waits for running downloads: give up and resume the queue.
#[tauri::command]
pub fn update_cancel(core: S<'_>) {
    core.update_gate
        .cancel
        .store(true, std::sync::atomic::Ordering::SeqCst);
}

/// True while the queue is held for an update.
#[tauri::command]
pub fn update_holding_queue(core: S<'_>) -> bool {
    core.update_gate
        .draining
        .load(std::sync::atomic::Ordering::SeqCst)
}

// ---- stats ---------------------------------------------------------------------------------

#[tauri::command]
pub async fn creator_stats(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    merged: Option<bool>,
) -> Result<CreatorStats> {
    let site = site(&site_id)?;
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        if merged.unwrap_or(false) {
            let copies = core.creator_copies(site, &service, &creator_id);
            core.group_stats(&service, &copies)
        } else {
            core.creator_stats(site, &service, &creator_id)
        }
    }).await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn refresh_creator_posts(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<()> {
    core.inner()
        .refresh_creator_posts(site(&site_id)?, service, creator_id);
    Ok(())
}

#[tauri::command]
pub async fn force_refresh_creator_posts(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    merged: bool,
) -> Result<()> {
    core.inner().force_refresh_creator_posts(site(&site_id)?, service, creator_id, merged)
}

/// Ping a site: API, a thumbnail and a real file download.
#[tauri::command]
pub async fn check_site(core: S<'_>, site_id: String) -> Result<crate::health::SiteCheck> {
    Ok(crate::health::check_site(core.inner(), site(&site_id)?).await)
}

// ---- library (everything downloaded) ------------------------------------------------------

fn opt_site(s: Option<String>) -> Result<Option<SiteId>> {
    s.filter(|s| !s.is_empty() && s != "all")
        .map(|s| site(&s))
        .transpose()
}

#[tauri::command]
pub async fn library_creators(
    core: S<'_>,
    site_id: Option<String>,
    q: Option<String>,
    sort: Option<String>,
) -> Result<Vec<LibraryCreator>> {
    let core = core.inner().clone();
    let site = opt_site(site_id)?;
    // Checks every downloaded file on disk: keep it off the async workers.
    tauri::async_runtime::spawn_blocking(move || {
        core.library_creators(
            site,
            q.as_deref().unwrap_or(""),
            sort.as_deref().unwrap_or("recent"),
        )
    })
    .await
    .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn library_posts(
    core: S<'_>,
    query: crate::core::LibraryQuery,
    offset: Option<i64>,
    limit: Option<i64>,
) -> Result<Page<LibraryPost>> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        core.library_search(
            &query,
            offset.unwrap_or(0),
            limit.unwrap_or(60).clamp(1, 200),
        )
    })
    .await
    .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn managed_creators(core: S<'_>) -> Result<Vec<ManagedCreator>> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.managed_creators())
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

/// Downloaded posts of one creator, newest post first.
#[tauri::command]
pub async fn creator_library_posts(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    offset: Option<i64>,
    limit: Option<i64>,
    all_sites: Option<bool>,
) -> Result<Page<LibraryPost>> {
    let core = core.inner().clone();
    let site = site(&site_id)?;
    tauri::async_runtime::spawn_blocking(move || {
        if all_sites.unwrap_or(false) {
            return core.merged_library_posts(
                site,
                &service,
                &creator_id,
                offset.unwrap_or(0),
                limit.unwrap_or(60).clamp(1, 200),
            );
        }
        core.library_posts_filtered(
            Some(site),
            Some((&service, &creator_id)),
            "",
            "published",
            offset.unwrap_or(0),
            limit.unwrap_or(60).clamp(1, 200),
        )
    })
    .await
    .map_err(|e| crate::error::Error::other(e.to_string()))?
}

// ---- links --------------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedLink {
    url: String,
    target: Option<crate::links::LinkTarget>,
}

/// Resolve links found in a post (by `creator_id` on `site_id`) to in-app
/// posts. At most 40 per call; answers are cached.
#[tauri::command]
pub async fn resolve_links(
    core: S<'_>,
    site_id: String,
    creator_id: String,
    urls: Vec<String>,
) -> Result<Vec<ResolvedLink>> {
    let site = site(&site_id)?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for url in urls.into_iter().filter(|u| seen.insert(u.clone())).take(40) {
        let target = core
            .resolve_link(site, &creator_id, &url)
            .await
            .unwrap_or(None);
        out.push(ResolvedLink { url, target });
    }
    Ok(out)
}

#[tauri::command]
pub async fn creator_tags(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<Vec<crate::sites::TagCount>> {
    core.creator_tags(site(&site_id)?, &service, &creator_id)
        .await
}

#[tauri::command]
pub async fn site_tags(core: S<'_>, site_id: String) -> Result<Vec<crate::sites::TagCount>> {
    core.site_tags(site(&site_id)?).await
}

/// The same creator on the other sites that have them (matched by the
/// platform's own ID).
#[tauri::command]
pub async fn creator_counterparts(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<Vec<Creator>> {
    Ok(core
        .inner()
        .counterparts(site(&site_id)?, &service, &creator_id)
        .await)
}

/// Look up all of My creators on the other active sites that have no match
/// stored yet.
#[tauri::command]
pub async fn link_all_my_creators(core: S<'_>) -> Result<crate::crosssite::LinkAll> {
    core.inner().link_all_my_creators().await
}

/// Follow one site's favorites (or cum.st bookmarks) on another site.
#[tauri::command]
pub async fn cross_follow_favorites(
    core: S<'_>,
    from: String,
    to: String,
    backfill: bool,
) -> Result<crate::crosssite::CrossImport> {
    core.inner()
        .cross_follow_favorites(site(&from)?, site(&to)?, backfill)
        .await
}

// ---- site favorites ------------------------------------------------------------------------

#[tauri::command]
pub async fn favorites_status(core: S<'_>) -> Result<Vec<FavoritesStatus>> {
    core.favorites_status()
}

/// Re-read favorites from one site, or from every logged-in site.
#[tauri::command]
pub async fn refresh_favorites(core: S<'_>, site_id: Option<String>) -> Result<()> {
    let core = core.inner().clone();
    let sites: Vec<SiteId> = match opt_site(site_id)? {
        Some(s) => vec![s],
        None => SiteId::ALL
            .into_iter()
            .filter(|s| core.http.has_session(*s) && core.settings().site_enabled(*s))
            .collect(),
    };
    for s in sites {
        let _ = core.refresh_favorites(s).await;
    }
    Ok(())
}

#[tauri::command]
pub async fn favorite_creators_list(
    core: S<'_>,
    include_followed: Option<bool>,
) -> Result<Vec<FavoriteCreator>> {
    core.merged_favorite_creators(include_followed.unwrap_or(false))
}

#[tauri::command]
pub async fn favorite_posts_list(core: S<'_>) -> Result<Vec<LibraryPost>> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.favorite_post_list(None))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn follow_all_favorites(core: S<'_>, backfill: bool) -> Result<usize> {
    core.inner().follow_all_favorites(backfill).await
}

#[tauri::command]
pub async fn download_favorite_posts(core: S<'_>) -> Result<usize> {
    core.inner().download_favorite_posts(None).await
}

/// A route from a `stashddl://` link that arrived before the window listened.
#[tauri::command]
pub fn take_pending_route(pending: State<'_, crate::deeplink::Pending>) -> Option<String> {
    pending.0.lock().take()
}

/// Which files of a post are also inside one of the creator's extracted
/// archives, and what the post's own archives share with other posts.
#[tauri::command]
pub async fn archive_links(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
) -> Result<crate::archives::PostArchiveLinks> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::archives::post_links(&core, &site_id, &service, &creator_id, &post_id)
    })
    .await
    .map_err(|e| crate::error::Error::other(e.to_string()))?
}

/// Extract a downloaded archive next to itself, trying `password` (when
/// given) and then the passwords found in its post.
#[tauri::command]
pub async fn extract_archive(
    core: S<'_>,
    id: i64,
    password: Option<String>,
) -> Result<crate::extract::Outcome> {
    crate::archives::extract_file(core.inner(), id, password, None).await
}

/// Read cheap archive metadata for a saved library file, when File details requests it.
#[tauri::command]
pub async fn library_archive_summary(core: S<'_>, id: i64) -> Result<Option<crate::extract::ArchiveSummary>> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let path = crate::media::dest_for_id(&core, id)?;
        crate::extract::archive_summary(std::path::Path::new(&path))
    })
    .await
    .map_err(|e| crate::error::Error::other(e.to_string()))
}

// ---- download sources ---------------------------------------------------------

#[tauri::command]
pub async fn download_sources() -> Vec<crate::sources::SourceInfo> {
    crate::sources::all()
}

#[tauri::command]
pub fn download_holds(core: S<'_>) -> crate::sources::HoldState {
    core.holds.state()
}

/// Lift a hold by hand: a source's (`source`), or the full-drive hold (none).
#[tauri::command]
pub async fn release_download_hold(core: S<'_>, source: Option<String>) -> Result<()> {
    match source {
        Some(src) => {
            core.holds.release(&src);
            // Its files were set to wait until the hold's end.
            let conn = core.db.conn()?;
            let rows: Vec<(i64, String, String)> = conn
                .prepare("SELECT id, url, site FROM downloads WHERE status = 'queued' AND next_attempt_at > ?1")?
                .query_map([crate::db::now()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<std::result::Result<_, _>>()?;
            for (id, url, site) in rows {
                if crate::sources::source_of(&url, &site) == src {
                    conn.execute(
                        "UPDATE downloads SET next_attempt_at = 0 WHERE id = ?1",
                        [id],
                    )?;
                }
            }
        }
        None => {
            core.holds.release_disk();
        }
    }
    core.dl_wake.notify_one();
    let _ = tauri::Emitter::emit(&core.app, "download-holds", ());
    Ok(())
}

#[tauri::command]
pub async fn unsupported_hosts(core: S<'_>) -> Result<Vec<crate::sources::UnsupportedHost>> {
    core.unsupported_hosts(5)
}

#[tauri::command]
pub async fn forget_link_host(core: S<'_>, host: String) -> Result<()> {
    core.forget_link_host(&host)
}

/// Save the unsupported-host log as JSON at `path`.
#[tauri::command]
pub async fn export_unsupported_hosts(core: S<'_>, path: String) -> Result<()> {
    std::fs::write(&path, core.export_unsupported_hosts()?)?;
    Ok(())
}

/// Download the files of one earlier version of a post (or of all of them).
#[tauri::command]
pub async fn download_revision(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
    revision: Option<String>,
) -> Result<usize> {
    let site = site(&site_id)?;
    let post = core.post(site, &service, &creator_id, &post_id).await?;
    let name = post
        .creator_name
        .clone()
        .unwrap_or_else(|| creator_id.clone());
    core.enqueue_revision_files(&post, &name, 10, |r, _| {
        revision.as_ref().is_none_or(|id| *id == r.id)
    })
}

/// What's known about each site's file servers (site checks and downloads).
/// How far the background read of favorite and followed creators' posts is.
#[tauri::command]
pub async fn link_scan_status() -> crate::linkscan::ScanStatus {
    crate::linkscan::status()
}

#[tauri::command]
pub fn site_health(core: S<'_>) -> Vec<crate::mirrors::SiteHealth> {
    core.mirrors.health()
}

/// Check every library file against the download folder (on request; the
/// library is otherwise trusted).
#[tauri::command]
pub async fn check_library_files(core: S<'_>, hash: bool) -> Result<crate::fileinfo::LibraryCheck> {
    crate::fileinfo::start_check(core.inner().clone(), hash)
}

#[tauri::command]
pub async fn library_check_status() -> crate::fileinfo::LibraryCheck {
    crate::fileinfo::check_status()
}

#[tauri::command]
pub async fn cancel_library_check() {
    crate::fileinfo::cancel_check()
}

#[tauri::command]
pub fn library_verify_status() -> crate::library_verify::Verification {
    crate::library_verify::status()
}

#[tauri::command]
pub fn start_library_verify(core: S<'_>) -> crate::library_verify::Verification {
    crate::library_verify::start(core.inner().clone())
}

#[tauri::command]
pub fn cancel_library_verify() {
    crate::library_verify::cancel();
}

#[tauri::command]
pub async fn preview_library_duplicates(core: S<'_>) -> Result<crate::library_verify::DuplicatePreview> {
    blocking(core, crate::library_verify::preview_duplicates).await
}

#[tauri::command]
pub async fn repair_library_mismatches(core: S<'_>, run_id: u64) -> Result<crate::library_verify::RepairResult> {
    blocking(core, move |c| crate::library_verify::queue_repairs(c, run_id)).await
}

#[tauri::command]
pub async fn delete_posts_content(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_ids: Vec<String>,
) -> Result<crate::deletions::DeleteResult> {
    let s = site(&site_id)?;
    blocking(core, move |c| c.delete_posts_content(s, &service, &creator_id, &post_ids)).await
}

#[tauri::command]
pub async fn delete_creator_content(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
) -> Result<crate::deletions::DeleteResult> {
    let s = site(&site_id)?;
    blocking(core, move |c| c.delete_creator_content(s, &service, &creator_id)).await
}

#[tauri::command]
pub async fn delete_skipped_files(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    dry_run: bool,
) -> Result<crate::deletions::DeleteResult> {
    let s = site(&site_id)?;
    blocking(core, move |c| c.delete_skipped_files(s, &service, &creator_id, dry_run)).await
}

#[tauri::command]
pub async fn undelete_post(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
) -> Result<usize> {
    let s = site(&site_id)?;
    blocking(core, move |c| c.undelete_post(s, &service, &creator_id, &post_id)).await
}

#[tauri::command]
pub async fn undelete_creator(core: S<'_>, site_id: String, service: String, creator_id: String) -> Result<usize> {
    let s = site(&site_id)?;
    blocking(core, move |c| c.undelete_creator(s, &service, &creator_id)).await
}

#[tauri::command]
pub async fn deleted_count(core: S<'_>, site_id: String, service: String, creator_id: String) -> Result<i64> {
    let s = site(&site_id)?;
    blocking(core, move |c| c.deleted_count(s, &service, &creator_id)).await
}

#[tauri::command]
pub async fn gif_suggestions(core: S<'_>) -> Result<Vec<crate::gifsuggest::GifSuggestion>> {
    blocking(core, move |c| c.gif_suggestions()).await
}

#[tauri::command]
pub async fn approve_gif_suggestion(core: S<'_>, site_id: String, service: String, creator_id: String) -> Result<()> {
    let s = site(&site_id)?;
    blocking(core, move |c| c.approve_gif_suggestion(s, &service, &creator_id)).await
}

#[tauri::command]
pub async fn dismiss_gif_suggestion(core: S<'_>, site_id: String, service: String, creator_id: String) -> Result<()> {
    let s = site(&site_id)?;
    blocking(core, move |c| c.dismiss_gif_suggestion(s, &service, &creator_id)).await
}

/// Export the booru cache to a folder (packs and manifest) to publish.
#[tauri::command]
pub async fn export_booru_cache(core: S<'_>, dir: String, booru: Option<String>) -> Result<crate::booru_share::Manifest> {
    let core = core.inner().clone();
    let contribution = match booru {
        Some(site) => Some((site, core.fetch_manifest().await?)),
        None => None,
    };
    tauri::async_runtime::spawn_blocking(move || {
        let _work = core.update_gate.begin_work().ok_or_else(|| crate::error::Error::other("an update is waiting"))?;
        match contribution {
            Some((site, manifest)) => core.export_booru_cache(std::path::Path::new(&dir), Some((&site, manifest))),
            None => core.export_booru_cache(std::path::Path::new(&dir), None),
        }
    })
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

/// Read the persisted contribution queue without starting any uploads.
#[tauri::command]
pub async fn contribution_queue_status(core: S<'_>) -> Result<crate::booru_share::ContributionQueueStatus> {
    blocking(core, crate::booru_share::contribution_queue_status).await
}

/// Start a confirmed single-site-at-a-time sharing queue with optional recurrence.
#[tauri::command]
pub async fn configure_contribution_queue(core: S<'_>, sites: Vec<String>, automatic: bool, one_shot: Option<bool>) -> Result<()> {
    blocking(core, move |c| crate::booru_share::configure_contribution_queue(c, sites, automatic, one_shot.unwrap_or(false))).await
}

/// Queue one failed contribution, or all failed contributions when no site is supplied.
#[tauri::command]
pub async fn retry_contribution_site(core: S<'_>, site: Option<String>) -> Result<usize> {
    blocking(core, move |c| crate::booru_share::retry_contribution_site(c, site)).await
}

/// Pause future work, or resume an already-confirmed queue.
#[tauri::command]
pub async fn set_contribution_queue_paused(core: S<'_>, paused: bool) -> Result<()> {
    blocking(core, move |c| crate::booru_share::set_contribution_queue_paused(c, paused)).await
}

/// Stop future local sharing without modifying any remote drafts.
#[tauri::command]
pub async fn stop_contribution_queue(core: S<'_>) -> Result<()> {
    blocking(core, crate::booru_share::stop_contribution_queue).await
}

/// Create a local one-site contribution after syncing its published cache.
#[tauri::command]
pub async fn prepare_booru_contribution(core: S<'_>, site: String) -> Result<Option<crate::booru_share::PreparedContribution>> {
    core.inner().prepare_booru_contribution(site).await.map(|(prepared, _)| prepared)
}

#[tauri::command]
pub async fn cache_submission_token_saved(core: S<'_>) -> Result<bool> {
    blocking(core, |c| crate::booru_share::contribution_token_saved(&c.db)).await
}

#[tauri::command]
pub async fn set_cache_submission_token(core: S<'_>, token: Option<String>) -> Result<bool> {
    blocking(core, move |c| crate::booru_share::set_contribution_token(&c.db, token.as_deref())).await
}

#[tauri::command]
pub async fn submit_prepared_booru_contribution(core: S<'_>, prepared_id: String) -> Result<String> {
    core.inner().submit_prepared_booru_contribution(prepared_id).await
}

/// Preview obsolete archives, or remove only the explicitly approved names.
#[tauri::command]
pub async fn clean_booru_export_archives(core: S<'_>, dir: String, approved: Option<Vec<String>>) -> Result<crate::booru_share::ArchiveCleanup> {
    core.inner().clean_export_archives(dir, approved).await
}

/// Add metadata from selected local V2 files, independently per archive.
#[tauri::command]
pub async fn import_booru_pack(core: S<'_>, paths: Vec<String>) -> Result<crate::booru_share::PeerImportReport> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.import_peer_booru_packs(paths))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn booru_share_status(core: S<'_>) -> Result<crate::booru_share::ShareStatus> {
    core.inner().booru_share_status().await
}

#[tauri::command]
pub fn booru_share_progress() -> Option<crate::booru_share::ShareProgress> {
    crate::booru_share::progress()
}

#[tauri::command]
pub async fn set_booru_pack_followed(core: S<'_>, booru: String, followed: bool) -> Result<()> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.set_booru_pack_followed(&booru, followed))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn clear_local_booru_cache(core: S<'_>, booru: String) -> Result<usize> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::booru_share::clear_local_booru_cache(&core, &booru))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

/// Download and import a published booru cache pack (a booru, or all).
#[tauri::command]
pub async fn download_booru_pack(core: S<'_>, booru: Option<String>) -> Result<usize> {
    core.inner().download_booru_pack(booru).await
}

/// Listed booru posts' download state, from the database (no booru asked).
#[tauri::command]
pub async fn booru_tag_creators(core: S<'_>) -> Result<Vec<crate::boorus::TagCreator>> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::boorus::tag_creators(&core.db.conn()?))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn booru_states(core: S<'_>, asks: Vec<crate::boorus::BooruStateAsk>) -> Result<Vec<crate::boorus::BooruState>> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::boorus::booru_states(&core.db.conn()?, &asks))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn booru_scan_status(core: S<'_>, booru: String) -> Result<crate::booru_scan_windows::ScanStatus> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::booru_scan_windows::status(&core,&booru))
        .await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn set_booru_scan_queued(core: S<'_>, booru: String, key: String, queued: bool, rescan: Option<bool>) -> Result<()> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::booru_scan_windows::set_queued(&core,&booru,&key,queued,rescan.unwrap_or(false)))
        .await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn queue_booru_scan_range(core: S<'_>, booru: String, start: String, end: String) -> Result<usize> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::booru_scan_windows::queue_range(&core, &booru, &start, &end))
        .await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn mark_booru_scan_window_reviewed(core: S<'_>, booru: String, key: String, reviewed: bool) -> Result<()> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::booru_scan_windows::mark_reviewed(&core,&booru,&key,reviewed))
        .await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn booru_scan_posts(core: S<'_>, booru: String, key: String, after: Option<String>) -> Result<Vec<crate::booru_scan_windows::ScanPost>> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::booru_scan_windows::posts(&core,&booru,&key,after.as_deref()))
        .await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn booru_cached_gap_ranges(core: S<'_>, booru: String, after_id: Option<String>) -> Result<crate::booru_gap_browser::GapPage> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = core.db.conn()?;
        crate::booru_gap_browser::page(&conn, &booru, after_id.as_deref())
    })
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn export_booru_gaps(
    core: S<'_>, booru: String, urls: bool, expected_count: String, path: Option<String>,
) -> Result<Option<String>> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::booru_gap_browser::export(&core.db, &booru, urls, &expected_count, path.as_deref().map(std::path::Path::new))
    }).await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn queue_booru_gap_check(core: S<'_>, booru: String, low_id: i64, high_id: i64) -> Result<()> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.queue_booru_gap_check(&booru, low_id, high_id))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn queue_booru_gap_checks(
    core: S<'_>,
    booru: String,
    ranges: Vec<crate::booru_fill::GapAuditRange>,
) -> Result<crate::booru_fill::GapAuditBatch> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.queue_booru_gap_checks(&booru, &ranges))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn clear_booru_gap_queue(core: S<'_>, booru: String) -> Result<usize> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.clear_booru_gap_queue(&booru))
        .await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn booru_cache_stats(core: S<'_>) -> Result<Option<crate::booru_cache_stats::CacheSnapshot>> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::booru_cache_stats::read(&core))
        .await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn recount_booru_cache_stats(core: S<'_>) -> Result<crate::booru_cache_stats::CacheSnapshot> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::booru_cache_stats::recount(&core))
        .await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn booru_fill_status(core: S<'_>) -> Result<crate::booru_fill::FillStatus> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.booru_fill_status())
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusSnapshot {
    jobs: Vec<crate::activity::Job>,
    net: crate::activity::Net,
    db: crate::activity::DbState,
    usage: Option<crate::activity::Usage>,
}

/// What's going on now, for the status panel (and the download graph).
/// `system`: also the app's CPU and memory use.
#[tauri::command]
pub async fn status_snapshot(system: bool) -> Result<StatusSnapshot> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut jobs = crate::activity::jobs();
        let check = crate::fileinfo::check_status();
        if check.running {
            jobs.push(crate::activity::Job {
                id: u64::MAX,
                kind: "library-check".into(),
                label: "Checking the library".into(),
                detail: String::new(),
                done: check.checked.max(0) as u64,
                total: check.total.max(0) as u64,
                started: 0,
                archive: None,
            });
        }
        let scan = crate::linkscan::status();
        if let Some(cur) = scan.current.filter(|_| scan.running) {
            jobs.push(crate::activity::Job {
                id: u64::MAX - 1,
                kind: "link-scan".into(),
                label: "Scanning posts for links".into(),
                detail: cur,
                done: 0,
                total: 0,
                started: 0,
                archive: None,
            });
        }
        Ok(StatusSnapshot {
            jobs,
            net: crate::activity::net(),
            db: crate::activity::db_state(),
            usage: if system { crate::activity::usage() } else { None },
        })
    })
    .await
    .map_err(|e| crate::error::Error::other(e.to_string()))?
}

/// Historical download-only metrics. Kept separate from the sidebar poll.
#[tauri::command]
pub async fn download_history(
    core: S<'_>,
    metric: crate::download_history::Metric,
    range: crate::download_history::Range,
    end: Option<i64>,
) -> Result<crate::download_history::History> {
    let db = core.db.clone();
    tauri::async_runtime::spawn_blocking(move || crate::download_history::history(&db, metric, range, end))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

/// A pasted booru link: the booru and the search that shows it.
#[tauri::command]
pub fn booru_link(url: String) -> Option<(String, String)> {
    crate::boorus::parse_link(&url).map(|(b, q)| (b.key().to_string(), q))
}

/// Where a pasted URL leads: a post or creator on one of the sites.
#[tauri::command]
pub async fn open_link(
    core: S<'_>,
    url: String,
    prefer: Option<String>,
) -> Result<Option<crate::links::OpenTarget>> {
    let prefer = prefer.and_then(|p| SiteId::parse(&p).ok());
    core.inner().open_link(&url, prefer).await
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Elsewhere {
    pub site: SiteId,
    pub url: String,
}

/// The same file (by SHA-256) in the same post on another site, for the
/// media viewer when the site's own copy won't load.
#[tauri::command]
pub async fn file_elsewhere(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
    url: String,
    sha256: Option<String>,
) -> Result<Option<Elsewhere>> {
    let core = core.inner().clone();
    let site = site(&site_id)?;
    let Some(sha) = sha256.or_else(|| crate::download::sha_in_path(&url)) else {
        return Ok(None);
    };
    Ok(core
        .file_on_other_site(site, &service, &creator_id, &post_id, &sha)
        .await
        .map(|(site, url)| Elsewhere { site, url }))
}

// ---- linked accounts & suggestions -----------------------------------------------------

/// The creator's other accounts (Patreon + SubscribeStar...), read from the
/// sites that list them when not read lately (`force`: now).
#[tauri::command]
pub async fn linked_accounts(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    force: Option<bool>,
) -> Result<Vec<crate::accounts::LinkedAccount>> {
    let site = site(&site_id)?;
    core.check_linked_accounts(site, &service, &creator_id, force.unwrap_or(false))
        .await;
    core.linked_accounts(&service, &core.account_id(Some(site), &service, &creator_id))
}

/// The ID a creator's linked accounts are kept under (see `account_id`).
fn account_id(core: &Core, site_id: Option<&str>, service: &str, creator_id: &str) -> String {
    core.account_id(site_id.and_then(|s| site(s).ok()), service, creator_id)
}

/// Take an account out of the creator's group (stays out when sites list it).
#[tauri::command]
pub async fn remove_linked_account(
    core: S<'_>,
    site_id: Option<String>,
    service: String,
    creator_id: String,
    other_service: String,
    other_id: String,
) -> Result<()> {
    let id = account_id(&core, site_id.as_deref(), &service, &creator_id);
    core.remove_linked_account(&service, &id, &other_service, &other_id)
}

/// Link an account to the creator by hand.
#[tauri::command]
pub async fn add_linked_account(
    core: S<'_>,
    site_id: Option<String>,
    service: String,
    creator_id: String,
    other_service: String,
    other_id: String,
    other_name: Option<String>,
) -> Result<()> {
    let id = account_id(&core, site_id.as_deref(), &service, &creator_id);
    core.add_linked_account(&service, &id, &other_service, &other_id, other_name.as_deref().unwrap_or(""))
}

/// Accounts taken out of the creator's group.
#[tauri::command]
pub async fn removed_linked_accounts(
    core: S<'_>,
    site_id: Option<String>,
    service: String,
    creator_id: String,
) -> Result<Vec<crate::accounts::LinkedAccount>> {
    let id = account_id(&core, site_id.as_deref(), &service, &creator_id);
    core.removed_linked_accounts(&service, &id)
}

/// Accounts to link by hand (a creator link, "service:id" or a name).
#[tauri::command]
pub async fn find_accounts(core: S<'_>, query: String) -> Result<Vec<crate::accounts::LinkedAccount>> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.find_accounts(&query))
        .await
        .map_err(|e| crate::error::Error::Other(e.to_string()))?
}

/// Possible other accounts of the followed creators.
/// Approve an account suggestion: the two accounts are linked (one
/// creator). With "follow linked accounts together" on, the other account
/// is followed like the followed one (new posts; existing ones aren't
/// queued); otherwise the suggestion is put away.
#[tauri::command]
pub async fn approve_account_suggestion(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    other_service: String,
    other_id: String,
    other_name: Option<String>,
    key: String,
) -> Result<()> {
    let core = core.inner().clone();
    let id = account_id(&core, Some(&site_id), &service, &creator_id);
    core.add_linked_account(&service, &id, &other_service, &other_id, other_name.as_deref().unwrap_or(""))?;
    let mut followed = false;
    if core.settings().follow_linked_accounts {
        let auto_download: bool = core
            .db
            .conn()?
            .query_row(
                "SELECT auto_download FROM subscriptions WHERE service = ?1 AND creator_id = ?2 ORDER BY auto_download DESC LIMIT 1",
                r2d2_sqlite::rusqlite::params![service, id],
                |r| r.get(0),
            )
            .unwrap_or(true);
        if let (Some(osite), _, _) = core.where_is(&other_service, &other_id)? {
            core.subscribe(osite, &other_service, &other_id, false, auto_download).await?;
            followed = true;
        }
    }
    if !followed {
        core.dismiss_suggestion(&key)?;
    }
    Ok(())
}

#[tauri::command]
pub async fn account_suggestions(core: S<'_>) -> Result<Vec<crate::accounts::AccountSuggestion>> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.account_suggestions())
        .await
        .map_err(|e| crate::error::Error::Other(e.to_string()))?
}

#[tauri::command]
pub async fn dismiss_suggestion(core: S<'_>, key: String) -> Result<()> {
    core.dismiss_suggestion(&key)
}

/// Read the linked accounts of the followed creators not read lately (up to
/// `limit` sites asked); returns how many were asked.
#[tauri::command]
pub async fn check_followed_links(core: S<'_>, limit: Option<usize>) -> Result<usize> {
    let mut network = core.http.network.enter()?;
    Ok(network.run(core.inner().check_followed_links(limit.unwrap_or(usize::MAX))).await?)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkMapStatus {
    /// Creators of the Kemono and Coomer lists read (or grouped through
    /// another's list), of all of them; accounts in groups.
    pub done: i64,
    pub total: i64,
    pub grouped: i64,
}

#[tauri::command]
pub async fn link_map_status(core: S<'_>) -> Result<LinkMapStatus> {
    let (done, total, grouped) = core.link_map_progress()?;
    Ok(LinkMapStatus { done, total, grouped })
}

/// Save the linked accounts found so far to a zip file; returns (links, creators read).
#[tauri::command]
pub async fn export_linked_accounts(core: S<'_>, path: String) -> Result<(usize, usize)> {
    core.export_linked_accounts(std::path::Path::new(&path))
}

/// Add linked accounts from an export; returns (new links, creators read).
#[tauri::command]
pub async fn import_linked_accounts(core: S<'_>, path: String) -> Result<(usize, usize)> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(&path)?.take(32 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    core.import_linked_accounts(&bytes)
}

/// Export a privacy-minimized canonical JSON contribution for manual review.
#[tauri::command]
pub async fn export_shared_creator_links(core: S<'_>, path: String) -> Result<(usize, usize)> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.export_shared_links(std::path::Path::new(&path)))
        .await.map_err(|e| crate::error::Error::other(e.to_string()))?
}

#[tauri::command]
pub async fn sync_shared_creator_links(core: S<'_>) -> Result<crate::accounts::SharedLinkSync> {
    let result = core.inner().sync_shared_links().await?;
    core.db.set_setting("shared_links_checked", &crate::db::now().to_string())?;
    Ok(result)
}

/// A platform's small icon (Kemono's), for rows of services.
#[tauri::command]
pub fn service_icon(core: S<'_>, service: String) -> String {
    let svc: String = service.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    format!("{}/static/small_icons/{svc}.png", core.http.base(crate::sites::SiteId::Kemono))
}

/// Today's log for the viewer (its last 2 MB), or all of it with `full`.
#[tauri::command]
pub async fn log_text(core: S<'_>, full: bool) -> Result<crate::logfile::LogText> {
    let data = core.dirs.data.clone();
    tauri::async_runtime::spawn_blocking(move || crate::logfile::latest(&data, full))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
        .map_err(|e| crate::error::Error::other(format!("could not read the log: {e}")))
}

#[tauri::command]
pub async fn open_log_folder(app: tauri::AppHandle<crate::core::Rt>, core: S<'_>) -> Result<()> {
    use tauri_plugin_opener::OpenerExt;
    let dir = core.dirs.data.join(crate::logfile::DIR);
    let _ = std::fs::create_dir_all(&dir);
    app.opener()
        .open_path(dir.to_string_lossy(), None::<&str>)
        .map_err(|e| crate::error::Error::other(e.to_string()))
}

/// What StashDDL keeps about a post's files (library, download, disk, Hydrus).
#[tauri::command]
pub async fn file_details(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
) -> Result<Vec<crate::filedetails::FileDetails>> {
    let core = core.inner().clone();
    let site = site(&site_id)?;
    tauri::async_runtime::spawn_blocking(move || core.file_details(site, &service, &creator_id, &post_id))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

/// One library file's details by its id.
#[tauri::command]
pub async fn library_file_details(core: S<'_>, id: i64) -> Result<Option<crate::filedetails::FileDetails>> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.library_file_details(id))
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

/// Posts flagged as having only previews of their files.
#[tauri::command]
pub async fn preview_posts(core: S<'_>) -> Result<Vec<crate::previews::PreviewPost>> {
    core.preview_posts(300)
}

/// What the boorus have of a post's downloaded files.
#[tauri::command]
pub async fn post_boorus(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
) -> Result<Vec<crate::boorus::FileBoorus>> {
    core.post_boorus(site(&site_id)?, &service, &creator_id, &post_id)
}

/// Look a post's downloaded files up on the boorus now.
#[tauri::command]
pub async fn booru_lookup_post(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    post_id: String,
) -> Result<usize> {
    let core = core.inner().clone();
    core.booru_lookup_post(site(&site_id)?, &service, &creator_id, &post_id).await
}

/// Log in to a Shimmie2 booru: returns the session cookies to keep as the
/// account's key. A remembered password stays in the system credential store.
#[tauri::command]
pub async fn booru_login(core: S<'_>, booru: String, user: String, pass: String, remember: Option<bool>) -> Result<String> {
    let pass = crate::logins::password_for(&core, crate::logins::BOORU, &booru, &user, pass)?;
    let session = crate::boorus::booru_login(&core.http, booru_key(&booru)?, &user, &pass).await?;
    crate::logins::after_login(core.inner(), crate::logins::BOORU, &booru, &user, &pass, remember)?;
    Ok(session)
}

/// The signed-in account's level on a Danbooru-family booru.
#[tauri::command]
pub async fn booru_account_info(core: S<'_>, booru: String, respect_cooldown: Option<bool>) -> Result<Option<crate::boorus::BooruAccountInfo>> {
    core.booru_account_info(booru_key(&booru)?, respect_cooldown.unwrap_or(false)).await
}

#[tauri::command]
pub async fn booru_stats(core: S<'_>) -> Result<crate::boorus::BooruStats> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.booru_stats())
        .await
        .map_err(|e| crate::error::Error::other(e.to_string()))?
}

/// Ask the boorus again about files they had nothing for.
#[tauri::command]
pub async fn booru_forget_misses(core: S<'_>) -> Result<usize> {
    let n = core.booru_forget_misses()?;
    crate::boorus::WAKE.notify_one();
    Ok(n)
}

fn booru_key(key: &str) -> Result<crate::boorus::Booru> {
    crate::boorus::Booru::parse(key).ok_or_else(|| crate::error::Error::other(format!("unknown booru: {key}")))
}

/// The creator on each booru that's on, as last checked.
#[tauri::command]
pub async fn creator_boorus(core: S<'_>, service: String, creator_id: String) -> Result<Vec<crate::boorus::CreatorBooru>> {
    core.creator_boorus(&service, &creator_id)
}

/// Find (or check again, when due or `force`) the creator on the boorus.
#[tauri::command]
pub async fn creator_boorus_refresh(
    core: S<'_>,
    service: String,
    creator_id: String,
    names: Vec<String>,
    force: bool,
) -> Result<Vec<crate::boorus::CreatorBooru>> {
    let core = core.inner().clone();
    core.creator_boorus_refresh(&service, &creator_id, &names, force).await
}

/// Set the creator's search on a booru by hand (empty: find it again).
#[tauri::command]
pub async fn set_creator_booru_search(
    core: S<'_>,
    service: String,
    creator_id: String,
    booru: String,
    search: Option<String>,
    names: Vec<String>,
) -> Result<Vec<crate::boorus::CreatorBooru>> {
    let core = core.inner().clone();
    core.set_creator_booru_search(&service, &creator_id, booru_key(&booru)?, search, &names).await
}

/// Browse the boorus by tags: one booru, or every booru that is on, merged.
#[tauri::command]
pub async fn booru_browse(core: S<'_>, search: String, booru: Option<String>, cursor: Option<String>) -> Result<crate::boorus::BooruPage> {
    let core = core.inner().clone();
    let only = match booru.as_deref() {
        Some(b) if !b.is_empty() => Some(booru_key(b)?),
        _ => None,
    };
    core.booru_browse(&search, only, cursor).await
}

/// Queue booru posts found by browsing (under their creator, or the search).
/// Open the booru's page in a window to pass its browser check.
#[tauri::command]
pub async fn open_booru_check(app: tauri::AppHandle<crate::core::Rt>, host: String, legacy_listing: Option<bool>) -> Result<()> {
    let b = crate::boorus::Booru::for_url(&format!("https://{host}/"))
        .or_else(|| crate::boorus::Booru::parse(&host))
        .ok_or(crate::error::Error::NotFound)?;
    if legacy_listing.unwrap_or(false) {
        crate::booru_check::open_legacy_overlay(&app, b)
    } else {
        crate::booru_check::open(&app, b, false)
    }
}

/// Confirm the legacy JSON listing after the user signs in.
#[tauri::command]
pub async fn booru_check_verify_legacy(app: tauri::AppHandle<crate::core::Rt>) -> Result<()> {
    crate::booru_check::verify_legacy_overlay(&app).await
}

/// Opens a post's Gofile link in its own window; files the user downloads
/// there are saved as the post's files.
#[tauri::command]
pub async fn open_gofile_window(
    app: tauri::AppHandle<crate::core::Rt>,
    site: String,
    service: String,
    creator_id: String,
    post_id: String,
    link: String,
) -> Result<()> {
    let site = crate::sites::SiteId::parse(&site)?;
    crate::gofile_browser::open(&app, site, service, creator_id, post_id, &link)
}

/// The post's Gofile links and how many files were saved from each window.
#[tauri::command]
pub async fn gofile_post_links(
    core: State<'_, Arc<Core>>,
    site: String,
    service: String,
    creator_id: String,
    post_id: String,
) -> Result<Vec<crate::gofile_browser::PostLink>> {
    let site = crate::sites::SiteId::parse(&site)?;
    crate::gofile_browser::post_links(&core, site, &service, &creator_id, &post_id)
}

/// Where the browser check's view goes in the main window (CSS pixels).
#[tauri::command]
pub fn booru_check_bounds(app: tauri::AppHandle<crate::core::Rt>, x: f64, y: f64, w: f64, h: f64) -> Result<()> {
    crate::booru_check::overlay_bounds(&app, x, y, w, h)
}

/// Close the browser check's view (its cookies are kept).
#[tauri::command]
pub fn booru_check_close(app: tauri::AppHandle<crate::core::Rt>) {
    crate::booru_check::close_overlay(&app, false);
}

#[tauri::command]
pub async fn booru_tag_suggestions(core: S<'_>, word: String, booru: Option<String>, local_only: Option<bool>) -> Result<Vec<crate::boorus::TagSuggestion>> {
    let only = booru.filter(|k| !k.is_empty()).and_then(|k| crate::boorus::Booru::parse(&k));
    core.booru_tag_suggestions(&word, only, local_only.unwrap_or(false)).await
}

#[tauri::command]
pub async fn queue_booru_browse(core: S<'_>, search: String, posts: Vec<crate::boorus::BooruPost>) -> Result<crate::boorus::BooruQueued> {
    let posts: Vec<_> = posts
        .into_iter()
        .filter(|p| match p.file_url.as_deref() {
            Some(u) => crate::boorus::Booru::is_booru_host(u),
            None => p.hidden.is_none() && p.booru.valid_post_id(&p.id),
        })
        .collect();
    core.queue_booru_browse(&search, &posts)
}

/// A page of the creator's posts on all of their boorus, each file once.
#[tauri::command]
pub async fn booru_creator_merged(
    core: S<'_>,
    service: String,
    creator_id: String,
    cursor: Option<String>,
) -> Result<crate::boorus::BooruPage> {
    let core = core.inner().clone();
    core.booru_creator_merged(&service, &creator_id, cursor).await
}

/// A page of the creator's posts on a booru.
#[tauri::command]
pub async fn booru_creator_posts(
    core: S<'_>,
    service: String,
    creator_id: String,
    booru: String,
    cursor: Option<String>,
) -> Result<crate::boorus::BooruPage> {
    let core = core.inner().clone();
    core.booru_creator_posts(&service, &creator_id, booru_key(&booru)?, cursor).await
}

/// Queue booru posts' original files for the creator (the gallery's
/// download buttons). Only files on the boorus' own hosts.
#[tauri::command]
pub async fn queue_booru_posts(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    creator_name: String,
    posts: Vec<crate::boorus::BooruPost>,
) -> Result<crate::boorus::BooruQueued> {
    let posts: Vec<_> = posts
        .into_iter()
        .filter(|p| match p.file_url.as_deref() {
            Some(u) => crate::boorus::Booru::is_booru_host(u),
            None => p.hidden.is_none() && p.booru.valid_post_id(&p.id),
        })
        .collect();
    core.queue_booru_posts(site(&site_id)?, &service, &creator_id, &creator_name, &posts, 1, false)
}

/// Queue every post of the creator's search on a booru.
#[tauri::command]
pub async fn queue_booru_creator(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    creator_name: String,
    booru: String,
) -> Result<crate::boorus::BooruQueued> {
    let core = core.inner().clone();
    core.queue_booru_creator(site(&site_id)?, &service, &creator_id, &creator_name, booru_key(&booru)?)
        .await
}

/// The creator's own blacklisted booru tags.
#[tauri::command]
pub async fn creator_blocked_tags(core: S<'_>, service: String, creator_id: String) -> Result<Vec<String>> {
    core.creator_blocked_tags(&service, &creator_id)
}

#[tauri::command]
pub async fn set_creator_blocked_tags(core: S<'_>, service: String, creator_id: String, tags: Vec<String>) -> Result<()> {
    core.set_creator_blocked_tags(&service, &creator_id, tags)
}

/// The boorus with downloaded files.
#[tauri::command]
pub async fn library_boorus(core: S<'_>) -> Result<Vec<crate::boorus::Booru>> {
    core.library_boorus()
}

/// The booru posts (and tags) of one file, by library id or hashes.
#[tauri::command]
pub async fn file_booru_posts(
    core: S<'_>,
    library_id: Option<i64>,
    md5: Option<String>,
    sha256: Option<String>,
) -> Result<Vec<crate::boorus::BooruPost>> {
    core.file_booru_posts(library_id, md5, sha256)
}

/// Whether the creator's booru posts are followed, and the counts.
#[tauri::command]
pub async fn booru_follow_info(core: S<'_>, service: String, creator_id: String) -> Result<crate::boorus::BooruFollowInfo> {
    core.booru_follow_info(&service, &creator_id)
}

/// Follow the creator's booru posts (`backfill`: queue the existing ones too).
#[tauri::command]
pub async fn booru_follow(
    core: S<'_>,
    site_id: String,
    service: String,
    creator_id: String,
    creator_name: String,
    backfill: bool,
) -> Result<()> {
    let core = core.inner().clone();
    core.booru_follow(site(&site_id)?, &service, &creator_id, &creator_name, backfill).await
}

#[tauri::command]
pub async fn booru_unfollow(core: S<'_>, service: String, creator_id: String) -> Result<()> {
    core.booru_unfollow(&service, &creator_id)
}

/// Put a booru post on the download blacklist, or take it off.
#[tauri::command]
pub async fn set_booru_blocked(core: S<'_>, booru: String, post_id: String, blocked: bool) -> Result<()> {
    core.set_booru_blocked(booru_key(&booru)?, &post_id, blocked)
}
