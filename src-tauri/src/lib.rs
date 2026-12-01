mod commands;
mod core;
mod db;
mod download;
mod error;
mod http;
mod media;
mod paths;
mod settings;
mod sites;
mod sync;
mod thumbs;

use std::sync::Arc;

use tauri::Manager;

use crate::core::Core;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,stashddl_lib=debug")).init();

    tauri::Builder::<core::Rt>::new()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .register_asynchronous_uri_scheme_protocol("thumb", |ctx, request, responder| {
            let core = ctx.app_handle().try_state::<Arc<Core>>().map(|s| s.inner().clone());
            tauri::async_runtime::spawn(async move {
                match core {
                    Some(core) => responder.respond(thumbs::handle(core, request).await),
                    None => responder.respond(
                        tauri::http::Response::builder().status(503).body(Vec::new()).unwrap(),
                    ),
                }
            });
        })
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            let cache_dir = app.path().app_cache_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            let thumbs_dir = cache_dir.join("thumbs");
            std::fs::create_dir_all(&thumbs_dir)?;

            let db = db::Db::open(&data_dir.join("stashddl.db"))?;
            let default_root = app
                .path()
                .download_dir()
                .map(|d| d.join("StashDDL"))
                .unwrap_or_else(|_| data_dir.join("downloads"));
            let settings = settings::Settings::load(&db, &default_root.to_string_lossy())?;
            let http = Arc::new(http::Http::new(db.clone())?);
            let core = Arc::new(Core::new(app.handle().clone(), db, http, settings, thumbs_dir));
            core.restore_sessions()?;
            app.manage(core.clone());

            let media_base = tauri::async_runtime::block_on(media::start(core.clone()))?;
            let _ = core.media_base.set(media_base);

            download::spawn_supervisor(core.clone());
            sync::spawn_scheduler(core.clone());

            // Housekeeping off the main thread.
            let hk = core.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let cap = hk.settings().thumb_cache_mb;
                match thumbs::prune(&hk.thumbs_dir, cap) {
                    Ok((bytes, removed)) => log::info!("thumb cache: {} MB, pruned {removed}", bytes / 1_048_576),
                    Err(e) => log::warn!("thumb cache prune failed: {e}"),
                }
                let _ = hk.db.cache_prune(14 * 24 * 3600);
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_sites,
            commands::get_settings,
            commands::save_settings,
            commands::search_creators,
            commands::get_creator,
            commands::get_creator_posts,
            commands::get_posts,
            commands::get_post,
            commands::get_post_download_states,
            commands::get_local_files,
            commands::open_local_file,
            commands::media_base,
            commands::get_index_status,
            commands::refresh_index,
            commands::download_post,
            commands::download_creator,
            commands::list_downloads,
            commands::download_summary,
            commands::pause_download,
            commands::resume_download,
            commands::remove_download,
            commands::retry_failed_downloads,
            commands::clear_finished_downloads,
            commands::set_paused,
            commands::list_subscriptions,
            commands::is_subscribed,
            commands::subscribe,
            commands::unsubscribe,
            commands::update_subscription,
            commands::sync_subscription,
            commands::sync_all,
            commands::get_accounts,
            commands::login,
            commands::logout,
            commands::get_favorites,
            commands::import_favorites,
            commands::set_site_favorite,
            commands::cache_info,
            commands::clear_cache,
        ])
        .run(tauri::generate_context!())
        .expect("error while running StashDDL");
}


#[cfg(test)]
mod live_tests;
