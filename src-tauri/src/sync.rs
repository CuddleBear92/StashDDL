//! Background scheduler that checks followed creators for new posts.

use std::sync::Arc;
use std::time::Duration;

use crate::core::Core;

/// Creators matched on other sites per scheduler round (every minute).
const LINK_BATCH: usize = 6;

pub fn spawn_scheduler(core: Arc<Core>) {
    tauri::async_runtime::spawn(async move {
        // Give the UI a moment to come up before the first round of requests.
        tokio::time::sleep(Duration::from_secs(5)).await;
        let mut first = true;
        loop {
            if !core.http.network.is_paused() {
                let force = first && core.settings().check_all_on_startup;
                first = false;
                run_due(&core, force).await;
                // Match My creators on the other sites, a few at a time.
                core.link_my_creators(LINK_BATCH).await;
                // Site favorites/bookmarks, every few hours per logged-in site.
                for site in core.favorites_due() {
                    let _ = core.refresh_favorites(site).await;
                }
            }
            tokio::select! {
                _ = core.sync_wake.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(60)) => {}
            }
        }
    });
}

/// Check every due subscription, one at a time (polite to the sites).
pub async fn run_due(core: &Arc<Core>, force: bool) {
    if core.http.network.is_paused() { return; }
    // Copies of followed creators linked since are followed too.
    match core.extend_follows().await {
        Ok(0) => {}
        Ok(n) => log::info!("following {n} more copies of followed creators on other sites"),
        Err(e) => log::warn!("following linked copies: {e}"),
    }
    let due = match core.due_subscriptions(force) {
        Ok(d) => d,
        Err(e) => {
            log::error!("sync: {e}");
            return;
        }
    };
    let job = (!due.is_empty()).then(|| crate::activity::start("sync", "Checking followed creators"));
    let count = due.len() as u64;
    for (i, (site, service, id)) in due.into_iter().enumerate() {
        if core.http.network.is_paused() { return; }
        if let Some(j) = &job {
            j.progress(i as u64, count);
        }
        if let Err(e) = core.sync_subscription(site, &service, &id).await {
            log::warn!("sync {}/{}/{}: {e}", site.as_str(), service, id);
        }
    }
    // Followed creators' booru posts.
    if !core.http.network.is_paused() {
        core.sync_booru_follows(force).await;
    }
}
