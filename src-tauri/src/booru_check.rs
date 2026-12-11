//! A booru behind a browser check (bot protection): the user passes the
//! check themselves in a window with the site's real page, and the booru's
//! requests then go with that window's cookies and User-Agent (the check's
//! clearance is tied to both) until they stop working.

use std::collections::HashMap;
use std::sync::LazyLock;

use parking_lot::Mutex;
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

use crate::boorus::Booru;
use crate::core::Rt;
use crate::error::{Error, Result};

/// The User-Agent of the check window: a browser's, marked as StashDDL.
/// The booru's requests use the same one while its cookies are used.
pub fn window_user_agent() -> String {
    format!("{} StashDDL/{}", crate::filehosts::BROWSER_UA, env!("CARGO_PKG_VERSION"))
}

/// Per booru: the Cookie header from the check window.
static SESSIONS: LazyLock<Mutex<HashMap<Booru, String>>> = LazyLock::new(Default::default);

/// The cookies and User-Agent to send to this booru, after the user passed
/// its browser check.
pub fn session(b: Booru) -> Option<(String, String)> {
    SESSIONS.lock().get(&b).map(|c| (c.clone(), window_user_agent()))
}

/// The booru asked for its browser check again: the cookies no longer do.
pub fn forget(b: Booru) {
    SESSIONS.lock().remove(&b);
}

fn label(b: Booru) -> String {
    format!("booru-check-{}", b.key().replace(|c: char| !c.is_ascii_alphanumeric(), "-"))
}

/// Open the booru's page in a window for the user to pass its browser
/// check. When it's closed, its cookies are kept for the booru's requests
/// and `booru-check-done` is emitted with the booru's key.
pub fn open(app: &tauri::AppHandle<Rt>, b: Booru) -> Result<()> {
    let label = label(b);
    if let Some(w) = app.get_webview_window(&label) {
        let _ = w.set_focus();
        return Ok(());
    }
    let url: tauri::Url = format!("https://{}/", b.host())
        .parse()
        .map_err(|_| Error::other("bad booru address"))?;
    let w = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(url.clone()))
        .title(format!("{} — pass the browser check, then close this window", b.def().label))
        .inner_size(1000.0, 760.0)
        .user_agent(&window_user_agent())
        .build()
        .map_err(|e| Error::other(format!("could not open the window: {e}")))?;
    let win = w.clone();
    let app = app.clone();
    w.on_window_event(move |e| {
        if let WindowEvent::CloseRequested { api, .. } = e {
            // Read the cookies before the window goes (off this thread:
            // reading them here can deadlock on Windows).
            api.prevent_close();
            let (win, app, url) = (win.clone(), app.clone(), url.clone());
            std::thread::spawn(move || {
                match win.cookies_for_url(url) {
                    Ok(list) if !list.is_empty() => {
                        let header = list
                            .iter()
                            .map(|c| format!("{}={}", c.name(), c.value()))
                            .collect::<Vec<_>>()
                            .join("; ");
                        log::info!(
                            "{}: browser check window closed with {} cookies ({})",
                            b.host(),
                            list.len(),
                            list.iter().map(|c| c.name().to_string()).collect::<Vec<_>>().join(", ")
                        );
                        SESSIONS.lock().insert(b, header);
                        crate::boorus::stop_resting(b);
                    }
                    Ok(_) => log::info!("{}: browser check window closed without cookies", b.host()),
                    Err(e) => log::warn!("{}: reading the check window's cookies: {e}", b.host()),
                }
                let _ = app.emit("booru-check-done", b.key());
                let _ = win.destroy();
            });
        }
    });
    Ok(())
}
