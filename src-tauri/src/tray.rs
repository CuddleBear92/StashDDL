//! The main window and the system tray icon. After an update installed
//! while the user was elsewhere (a game, another app), the app comes back
//! hidden in the tray instead of opening over what they're doing.

use std::time::{SystemTime, UNIX_EPOCH};

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WebviewWindowBuilder};

use crate::core::Rt;

/// How long after writing it the "start in the tray" note counts (an
/// update's install and restart take well under this).
const QUIET_FOR_SECS: u64 = 10 * 60;

fn marker() -> std::path::PathBuf {
    std::env::temp_dir().join("stashddl-start-in-tray")
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Note that the next start (after this update) should stay in the tray.
pub fn start_next_in_tray() {
    if let Err(e) = std::fs::write(marker(), unix_now().to_string()) {
        log::warn!("could not note a quiet restart: {e}");
    }
}

/// Whether this start follows an update that asked for a quiet restart
/// (the note is used up).
fn take_quiet_start() -> bool {
    let Ok(text) = std::fs::read_to_string(marker()) else {
        return false;
    };
    let _ = std::fs::remove_file(marker());
    text.trim()
        .parse::<u64>()
        .is_ok_and(|t| unix_now().saturating_sub(t) < QUIET_FOR_SECS)
}

/// Whether the user is looking at the app right now.
pub fn in_use(app: &AppHandle<Rt>) -> bool {
    app.get_webview_window("main").is_some_and(|w| {
        w.is_visible().unwrap_or(false)
            && !w.is_minimized().unwrap_or(false)
            && w.is_focused().unwrap_or(false)
    })
}

/// Bring the main window up and give it focus (the user asked for it).
pub fn show_main(app: &AppHandle<Rt>) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Make the main window (hidden in the tray after a quiet update restart)
/// and the tray icon.
pub fn setup(app: &tauri::App<Rt>) -> tauri::Result<()> {
    let quiet = take_quiet_start();
    if let Some(cfg) = app.config().app.windows.iter().find(|w| w.label == "main") {
        let mut b = WebviewWindowBuilder::from_config(app.handle(), cfg)?;
        // The Windows caption is tiny; use a readable face instead of
        // shrinking the full mascot badge. Keep the tray and bundle icons.
        #[cfg(windows)]
        match image::load_from_memory(include_bytes!("../icons/window-face.png")) {
            Ok(icon) => {
                let icon = icon.into_rgba8();
                let (width, height) = icon.dimensions();
                b = b.icon(tauri::image::Image::new_owned(icon.into_raw(), width, height))?;
            }
            Err(e) => log::warn!("could not decode the window icon: {e}"),
        }
        if quiet {
            log::info!("restarted after an update: staying in the tray");
            b = b.visible(false).focused(false);
        }
        b.build()?;
    }
    let open = MenuItem::with_id(app, "open", "Open StashDDL", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &quit])?;
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("StashDDL")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, ev| match ev.id().as_ref() {
            "open" => show_main(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, ev| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}
