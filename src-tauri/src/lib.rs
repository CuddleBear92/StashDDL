mod accounts;
pub(crate) mod activity;
mod download_history;
mod logins;
mod allsites;
mod archives;
mod backup;
mod booru_check;
mod booru_cache_stats;
mod booru_fill;
mod booru_gap_browser;
mod booru_scan_windows;
mod booru_verify;
mod booru_share;
mod booru_tag_store;
mod booru_url_store;
mod boorus;
mod filedetails;
mod logfile;
mod previews;
mod autotags;
mod blocks;
mod ci;
mod commands;
mod core;
mod credential_vault;
mod legacy_credentials;
mod creator_search;
mod creator_post_files;
mod creator_lists;
mod creator_profiles;
mod browse_files;
mod crosssite;
mod db;
mod db_optimization;
mod deeplink;
mod deletions;
mod gifsuggest;
mod devalue;
mod download;
mod error;
mod external;
mod filen;
mod extract;
mod fileinfo;
mod filehosts;
mod gofile_browser;
mod filters;
mod health;
mod http;
mod hydrus;
mod hydrus_cleanup;
mod hydrus_push;
mod hydrus_store;
mod links;
mod linkscan;
mod library_verify;
mod media;
mod saved_file_gallery;
mod pdf_images;
mod mirror_store;
mod mirrors;
mod network_gate;
mod ondisk;
#[cfg(windows)]
mod outbound_drag;
mod passwords;
mod locked_links;
mod paths;
mod safe_open;
mod proxy;
mod relayout;
mod reports;
mod relocate;
mod revisions;
mod settings;
mod sites;
mod sources;
mod storage;
#[cfg(any(windows, test))]
mod storage_migration;
mod sync;
mod throttle;
mod thumbs;
mod tray;
mod window_state;
mod updates;
mod update_maintenance;
mod variants;
mod versions;

use std::sync::Arc;

use tauri::Manager;

use crate::core::Core;

fn start_background_workers(core: Arc<Core>) {
    core.db.spawn_checkpoints();
    // Repair the old account grouping once before any worker uses it.
    if let Err(e) = core.ensure_account_groups() {
        log::warn!("account groups: {e}");
    }

    {
        let core = core.clone();
        tauri::async_runtime::spawn_blocking(move || {
            if let Err(e) = archives::resume_archive_downloads(&core) {
                log::warn!("resuming archive downloads: {e}");
            }
        });
    }
    download::spawn_supervisor(core.clone());
    mirrors::spawn(core.clone());
    linkscan::spawn(core.clone());
    reports::spawn(core.clone());
    previews::spawn(core.clone());
    boorus::spawn(core.clone());
    sync::spawn_scheduler(core.clone());
    hydrus::spawn(core.clone());
    hydrus_push::spawn(core.clone());
    booru_fill::spawn(core.clone());
    booru_share::spawn(core.clone());
    logins::spawn(core.clone());
    // A rearranging into a new folder pattern that didn't finish
    // (app closed, updated or crashed): carry on.
    tauri::async_runtime::spawn(relayout::resume_pending(core.clone()));
    core.check_version_suggestions_later();
    // My creators' stats worked out ahead, so the page opens fast.
    {
        let core = core.clone();
        std::thread::spawn(move || {
            if let Err(e) = core.managed_creators() {
                log::warn!("My creators ahead of time: {e}");
            }
            if let Err(e) = core.sync_all_rule_blocks() {
                log::warn!("file rules to blacklist: {e}");
            }
        });
    }
    // Creator lists loaded page by page (cum.st): checked now and
    // then, each run decides whether it's due.
    {
        let core = core.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            loop {
                for site in sites::SiteId::ALL {
                    if !site.has_creator_index() && !core.http.network.is_paused() {
                        core.ensure_creator_pages(site);
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(10 * 60)).await;
            }
        });
    }

    // Independent of Booru sharing: anonymous public creator map download only.
    {
        let core = core.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let mut retry_after = 0;
            loop {
                if core.settings().sync_shared_creator_links && !core.http.network.is_paused() {
                    let now = crate::db::now();
                    let setting_time = |key| core.db.get_setting(key).ok().flatten()
                        .and_then(|t| t.parse::<i64>().ok()).unwrap_or(0);
                    let last = setting_time("shared_links_checked");
                    // Anonymous conditional requests: normally hourly; during
                    // the hour after submitting a draft, check every five minutes.
                    // The follow-up deadline survives restarts, and sync opt-out
                    // and network pause remain authoritative.
                    let interval = if now < setting_time("shared_profiles_followup_until") { 300 } else { 3600 };
                    let first_profile_stats = core.profile_publication().ok().flatten().is_none();
                    if now >= retry_after && (first_profile_stats || now.saturating_sub(last) >= interval) {
                        match core.sync_shared_links().await {
                            Ok(_) => { let _ = core.db.set_setting("shared_links_checked", &now.to_string()); }
                            Err(e) => { log::warn!("shared creator links: {e}"); retry_after = now + 900; }
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(300)).await;
            }
        });
    }

    // Followed creators' linked accounts (other platforms), read
    // slowly in the background and kept.
    {
        let core = core.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(5 * 60)).await;
            if let Err(e) = core.import_bundled_links() {
                log::warn!("bundled linked accounts: {e}");
            }
            if let Err(e) = core.ensure_account_groups() {
                log::warn!("account groups: {e}");
            }
            loop {
                // Followed creators first, then everyone else
                // (Settings), a few seconds apart.
                let n = if core.http.network.is_paused() { 0 } else { core.check_followed_links(30).await };
                if n > 0 {
                    log::info!("linked accounts: read {n} lists of followed creators");
                }
                let (m, failed) = if n == 0 { core.map_linked_accounts(100).await } else { (0, false) };
                let pause = if failed {
                    30 * 60
                } else if n > 0 || m > 0 {
                    60
                } else {
                    20 * 60
                };
                tokio::time::sleep(std::time::Duration::from_secs(pause)).await;
            }
        });
    }

    // Hash-based thumbnail cleanup visits only files queued by a library change.
    let thumbnails = core.clone();
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let core = thumbnails.clone();
            let _ = tauri::async_runtime::spawn_blocking(move || {
                if let Err(e) = media::prune_sharded_thumbs(&core) {
                    log::warn!("library thumbnail cleanup: {e}");
                }
            }).await;
        }
    });

    // Large cache scans compete with foreground reads on startup. Give
    // navigation and the download queue time to settle before housekeeping.
    let hk = core.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(120)).await;
        let _ = tauri::async_runtime::spawn_blocking(move || {
            let cap = hk.settings().thumb_cache_mb;
            match thumbs::prune(&hk.thumbs_dir, cap) {
                Ok((bytes, removed)) => {
                    log::info!("thumb cache: {} MB, pruned {removed}", bytes / 1_048_576)
                }
                Err(e) => log::warn!("thumb cache prune failed: {e}"),
            }
            match media::prune_library_thumbs(&hk) {
                0 => {}
                n => log::info!("library thumbnails: removed {n} of files no longer there"),
            }
            match hk.prune_post_cache(hk.settings().post_cache_mb) {
                Ok((_, 0)) => {}
                Ok((bytes, n)) => {
                    log::info!("post cache: {} MB, pruned {n} posts", bytes / 1_048_576)
                }
                Err(e) => log::warn!("post cache prune failed: {e}"),
            }
            let _ = hk.db.cache_prune(14 * 24 * 3600);
            match hk.backfill_link_files() {
                Ok(0) => {}
                Ok(n) => log::info!("wrote link files for {n} downloaded posts"),
                Err(e) => log::warn!("link file backfill failed: {e}"),
            }
        }).await;
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,stashddl_lib=debug"),
    )
    // Local time, so the lines match the day the file is named after.
    .format(|buf, r| {
        use std::io::Write;
        writeln!(
            buf,
            "[{} {:<5} {}] {}",
            chrono::Local::now().format("%Y-%m-%dT%H:%M:%S"),
            r.level(),
            r.target(),
            r.args()
        )
    })
    .target(env_logger::Target::Pipe(Box::new(logfile::Sink)))
    .init();

    tauri::Builder::<core::Rt>::new()
        // First, so a second launch (e.g. opening a stashddl:// link) hands its
        // arguments to the running app and quits. With the deep-link feature
        // the links among them reach the deep-link handler below.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            tray::show_main(app);
        }))
        .plugin(tauri_plugin_deep_link::init())
        .manage(deeplink::Pending::default())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .register_asynchronous_uri_scheme_protocol("thumb", |ctx, request, responder| {
            let core = ctx
                .app_handle()
                .try_state::<Arc<Core>>()
                .map(|s| s.inner().clone());
            tauri::async_runtime::spawn(async move {
                match core {
                    Some(core) => responder.respond(thumbs::handle(core, request).await),
                    None => responder.respond(
                        tauri::http::Response::builder()
                            .status(503)
                            .body(Vec::new())
                            .unwrap(),
                    ),
                }
            });
        })
        .setup(|app| {
            // The singleton is already active. Resolve/migrate data before
            // opening the window, logs, optimizer, or database.
            let dirs = match storage::resolve(app) {
                Ok(dirs) => dirs,
                Err(e) => {
                    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
                    let handle = app.handle().clone();
                    app.dialog()
                        .message(e.to_string())
                        .title("The Argonaut could not open its data")
                        .kind(MessageDialogKind::Error)
                        .show(move |_| handle.exit(1));
                    return Ok(());
                }
            };
            // The rest of setup (links it was opened with) may show the window.
            tray::setup(app, &dirs.data)?;
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                // Register the scheme for this exe (installers do it too, but
                // the portable build and moved installs need it at runtime).
                #[cfg(any(windows, target_os = "linux"))]
                if let Err(e) = app.deep_link().register_all() {
                    log::warn!("could not register Argonaut app links: {e}");
                }
                let handle = app.handle().clone();
                app.deep_link().on_open_url(move |ev| {
                    let urls: Vec<String> = ev.urls().iter().map(|u| u.to_string()).collect();
                    deeplink::handle(&handle, &urls);
                });
                // Launched by a link.
                if let Ok(Some(urls)) = app.deep_link().get_current() {
                    let urls: Vec<String> = urls.iter().map(|u| u.to_string()).collect();
                    deeplink::handle(app.handle(), &urls);
                }
            }
            logfile::start(&dirs.data);
            log::info!(
                "data folder: {} ({})",
                dirs.data.display(),
                if dirs.portable {
                    "portable"
                } else {
                    "installed"
                }
            );
            backup::clean_abandoned(&dirs.data);
            // A backup chosen in Settings → Updates replaces the database.
            if update_maintenance::start(app.handle(), &dirs.data, dirs.portable)? {
                return Ok(());
            }
            if db_optimization::start(app.handle(), &dirs.data)? {
                return Ok(());
            }
            backup::apply_pending(&dirs.data);
            let db = db::Db::open(&dirs.db_path())?;
            let settings = settings::Settings::load(&db, &storage::default_download_root(&dirs))?;
            boorus::register_boards(&settings.boorus.booru_org);
            let http = Arc::new(http::Http::new(db.clone())?);
            http.restore_github_token();
            booru_check::init(app.handle().clone(), &dirs.data);
            let core = Arc::new(Core::new(app.handle().clone(), db, http, settings, dirs));
            core.restore_sessions()?;
            core.load_blacklist()?;
            updates::cleanup_old_exe();
            app.manage(core.clone());
            // The checkpoint worker handles leftover WAL pages off the
            // window's setup thread; the log is trimmed on clean exit.
            download_history::start(core.db.clone());
            activity::spawn_sampler();

            let media_base = tauri::async_runtime::block_on(media::start(core.clone()))?;
            let _ = core.media_base.set(media_base);
            deeplink::start(app.handle(), &core.db);

            // Give the foreground UI and database reads a head start before
            // resuming queued transfers or starting automated scans.
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                let _ = tauri::async_runtime::spawn_blocking(move || start_background_workers(core)).await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            db_optimization::database_optimization_status,
            db_optimization::database_optimization_start,
            db_optimization::database_optimization_progress,
            db_optimization::database_optimization_leave,
            update_maintenance::update_maintenance_choose,
            commands::get_sites,
            commands::hydrus_status,
            commands::hydrus_test,
            commands::hydrus_request_access,
            commands::hydrus_recheck,
            commands::hydrus_rebuild_folders,
            commands::hydrus_resend,
            commands::hydrus_cleanup_preview,
            commands::hydrus_cleanup_run,
            commands::hydrus_picks,
            commands::hydrus_recheck_files,
            commands::hydrus_find_files,
            commands::hydrus_tag_kinds,
            commands::hydrus_export_siblings,
            commands::hydrus_creator_tags,
            commands::hydrus_set_creator_tags,
            commands::hydrus_set_creator_clients,
            commands::hydrus_set_post_clients,
            commands::hydrus_creator_overview,
            commands::take_pending_route,
            commands::extract_archive,
            commands::library_archive_summary,
            saved_file_gallery::saved_file_gallery,
            pdf_images::begin_pdf_image_export,
            pdf_images::save_pdf_image,
            pdf_images::end_pdf_image_export,
            commands::get_settings,
            commands::network_status,
            commands::set_network_status,
            commands::save_settings,
            commands::search_creators,
            creator_lists::creator_lists,
            creator_lists::edit_creator_list,
            creator_lists::creator_list_cover,
            creator_lists::export_creator_list,
            creator_lists::import_creator_list,
            commands::get_creator,
            commands::get_creator_posts,
            commands::get_posts,
            commands::get_post,
            commands::get_post_download_states,
            commands::creator_post_files,
            commands::browse_file_index,
            commands::get_local_files,
            commands::open_local_file,
            commands::drag_library_file,
            commands::drag_library_files,
            commands::delete_library_file,
            commands::creator_filter,
            commands::filter_preview,
            commands::set_creator_filter,
            commands::tag_lines,
            commands::preferred_site,
            commands::changelog,
            commands::log_text,
            commands::file_details,
            commands::library_file_details,
            commands::booru_states,
            commands::booru_tag_creators,
            commands::saved_login,
            commands::saved_site_accounts,
            commands::forget_site_account,
            commands::forget_saved_login,
            commands::legacy_credential_copies,
            commands::remove_legacy_credential_copies,
            commands::preview_posts,
            commands::post_boorus,
            commands::booru_lookup_post,
            commands::booru_stats,
            commands::booru_account_info,
            commands::booru_login,
            commands::booru_sites,
            commands::booru_post_url,
            commands::booru_page_thumb,
            commands::booru_file_name,
            commands::booru_org_directory,
            commands::booru_org_name,
            commands::booru_forget_misses,
            commands::creator_boorus,
            commands::creator_boorus_refresh,
            commands::set_creator_booru_search,
            commands::booru_creator_posts,
            commands::booru_creator_merged,
            commands::booru_browse,
            commands::queue_booru_browse,
            commands::booru_tag_suggestions,
            commands::open_booru_check,
            commands::booru_check_verify_legacy,
            commands::open_gofile_window,
            commands::gofile_post_links,
            commands::booru_check_bounds,
            commands::booru_check_close,
            commands::queue_booru_posts,
            commands::queue_booru_creator,
            commands::set_booru_blocked,
            commands::booru_follow_info,
            commands::file_booru_posts,
            commands::library_boorus,
            commands::creator_blocked_tags,
            commands::set_creator_blocked_tags,
            commands::booru_follow,
            commands::booru_unfollow,
            commands::open_log_folder,
            commands::post_reports,
            commands::retry_post_reports,
            commands::set_preferred_site,
            commands::set_tag_lines,
            commands::tag_preview,
            commands::delete_filtered_files,
            commands::file_elsewhere,
            commands::version_rule,
            commands::set_version_rule,
            commands::version_preview,
            commands::delete_lower_versions,
            commands::check_library_files,
            commands::delete_posts_content,
            commands::delete_creator_content,
            commands::delete_skipped_files,
            commands::undelete_post,
            commands::undelete_creator,
            commands::deleted_count,
            commands::gif_suggestions,
            commands::open_link,
            commands::booru_link,
            commands::booru_fill_status,
            commands::booru_cache_stats,
            commands::recount_booru_cache_stats,
            commands::queue_booru_gap_check,
            commands::booru_scan_status,
            commands::set_booru_scan_queued,
            commands::queue_booru_scan_range,
            commands::mark_booru_scan_window_reviewed,
            commands::booru_scan_posts,
            commands::queue_booru_gap_checks,
            commands::clear_booru_gap_queue,
            commands::booru_cached_gap_ranges,
            commands::export_booru_gaps,
            commands::status_snapshot,
            commands::download_history,
            commands::export_booru_cache,
            commands::contribution_queue_status,
            commands::configure_contribution_queue,
            commands::retry_contribution_site,
            commands::set_contribution_queue_paused,
            commands::stop_contribution_queue,
            commands::prepare_booru_contribution,
            commands::submit_prepared_booru_contribution,
            booru_share::creator_profile_upload::preview_creator_profile_upload,
            booru_share::creator_profile_upload::submit_creator_profile_upload,
            commands::cache_submission_token_saved,
            commands::set_cache_submission_token,
            commands::clean_booru_export_archives,
            commands::import_booru_pack,
            commands::booru_share_status,
            commands::booru_share_progress,
            commands::set_booru_pack_followed,
            commands::clear_local_booru_cache,
            commands::download_booru_pack,
            commands::approve_gif_suggestion,
            commands::dismiss_gif_suggestion,
            commands::library_check_status,
            commands::cancel_library_check,
            commands::library_verify_status,
            commands::start_library_verify,
            commands::cancel_library_verify,
            commands::preview_library_duplicates,
            commands::repair_library_mismatches,
            commands::version_suggestion,
            commands::lower_versions,
            commands::version_playback_fallback,
            commands::version_candidates,
            commands::version_suggestions,
            commands::locked_link_posts,
            commands::check_version_suggestions,
            commands::dismiss_version_suggestion,
            commands::undelete_file,
            commands::block_file,
            commands::block_viewer_attachment,
            commands::unblock_file,
            commands::block_post,
            commands::unblock_post,
            commands::list_blocks,
            commands::open_local_folder,
            commands::external_picture,
            commands::external_media,
            commands::disk_usage,
            commands::change_download_root,
            commands::relayout_library,
            commands::test_proxy,
            commands::site_icon,
            commands::creator_prefs,
            commands::set_creator_prefs,
            commands::media_base,
            commands::library_video_still,
            commands::library_thumbnail_migration,
            commands::archive_links,
            commands::open_extracted_folder,
            commands::list_extracted,
            commands::extracted_file_details,
            commands::remove_extracted_member,
            commands::extracted_video_still,
            commands::download_sources,
            commands::download_holds,
            commands::release_download_hold,
            commands::unsupported_hosts,
            commands::forget_link_host,
            commands::export_unsupported_hosts,
            commands::download_revision,
            commands::site_health,
            commands::link_scan_status,
            commands::storage_info,
            commands::set_portable,
            commands::is_blacklisted,
            commands::blacklist_add,
            commands::blacklist_remove,
            commands::list_blacklist,
            commands::creator_folder,
            commands::open_creator_folder,
            commands::check_update,
            commands::backups_list,
            commands::backup_now,
            commands::export_database_copy,
            commands::backup_restore,
            commands::backups_open_folder,
            commands::build_channel,
            commands::build_status,
            commands::github_token_active,
            commands::set_github_token,
            commands::library_creators,
            commands::library_posts,
            commands::managed_creators,
            commands::creator_library_posts,
            commands::check_site,
            commands::resolve_links,
            commands::favorites_status,
            commands::refresh_favorites,
            commands::favorite_creators_list,
            commands::favorite_posts_list,
            commands::follow_all_favorites,
            commands::download_favorite_posts,
            commands::creator_stats,
            commands::link_all_my_creators,
            commands::search_all_creators,
            commands::get_all_posts,
            commands::get_merged_creator_posts,
            commands::get_merged_post,
            commands::linked_accounts,
            commands::account_suggestions,
            commands::approve_account_suggestion,
            commands::dismiss_suggestion,
            commands::check_followed_links,
            commands::link_map_status,
            commands::export_linked_accounts,
            commands::export_shared_creator_links,
            commands::sync_shared_creator_links,
            creator_profiles::creator_profiles_list,
            creator_profiles::creator_profile_cache_stats,
            creator_profiles::creator_profile_block_query,
            creator_profiles::creator_profile_set_name,
            creator_profiles::creator_profile_set_social,
            creator_profiles::creator_profile_social_links,
            creator_profiles::export_creator_profiles,
            commands::import_linked_accounts,
            commands::service_icon,
            commands::remove_linked_account,
            commands::add_linked_account,
            commands::removed_linked_accounts,
            commands::find_accounts,
            commands::download_merged_post,
            commands::creator_copies,
            commands::refresh_creator_posts,
            commands::force_refresh_creator_posts,
            commands::install_update,
            commands::update_install_now,
            commands::update_cancel,
            commands::update_holding_queue,
            commands::get_index_status,
            commands::refresh_index,
            commands::download_post,
            commands::download_post_selection,
            commands::post_queued_files,
            commands::download_creator,
            commands::list_downloads,
            commands::download_summary,
            commands::download_queue_sources,
            commands::set_download_source_paused,
            commands::pause_download,
            commands::resume_download,
            commands::remove_download,
            commands::retry_failed_downloads,
            commands::clear_downloads,
            commands::set_paused,
            commands::list_subscriptions,
            commands::is_subscribed,
            commands::subscribe,
            commands::unsubscribe,
            commands::update_subscription,
            commands::sync_subscription,
            commands::sync_all,
            commands::creator_counterparts,
            commands::creator_tags,
            commands::site_tags,
            commands::cross_follow_favorites,
            commands::get_accounts,
            commands::login,
            commands::logout,
            commands::host_accounts,
            commands::host_login,
            commands::host_logout,
            commands::get_favorites,
            commands::import_favorites,
            commands::set_site_favorite,
            commands::cache_info,
            commands::clear_cache,
        ])
        .build(tauri::generate_context!())
        .expect("error while running The Argonaut")
        .run(|app, event| {
            // A clean exit leaves the database whole and the log file empty.
            if let tauri::RunEvent::Exit = event {
                window_state::flush(app);
                booru_share::discard_prepared_contributions();
                if let Some(core) = app.try_state::<std::sync::Arc<core::Core>>() {
                    if let Err(err) = download_history::flush(&core.db, true) {
                        log::warn!("download history on exit: {err}");
                    }
                    match core.db.checkpoint(true, 5000) {
                        Ok((log, done)) => log::info!("database checkpoint on exit: {done}/{log} pages"),
                        Err(e) => log::warn!("database checkpoint on exit: {e}"),
                    }
                }
            }
        });
}

#[cfg(test)]
mod live_tests;
