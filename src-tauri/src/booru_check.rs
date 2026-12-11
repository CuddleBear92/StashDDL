//! A booru behind a browser check (bot protection): the user passes the
//! check themselves in a window with the site's real page, and the booru's
//! requests then go with that window's cookies and User-Agent (the check's
//! clearance is tied to both) until they stop working.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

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

/// Per booru: the Cookie header from the check window, and the User-Agent
/// it was passed with (the clearance is tied to it, so a newer app version
/// keeps sending the old one).
static SESSIONS: LazyLock<Mutex<HashMap<Booru, (String, String)>>> = LazyLock::new(Default::default);
static APP: OnceLock<tauri::AppHandle<Rt>> = OnceLock::new();
/// Where the sessions are kept between runs.
static FILE: OnceLock<PathBuf> = OnceLock::new();
/// When each booru's window was last opened on its own.
static REOPENED: LazyLock<Mutex<HashMap<Booru, Instant>>> = LazyLock::new(Default::default);

#[derive(Serialize, Deserialize)]
struct Saved {
    cookies: String,
    user_agent: String,
}

/// At start: the sessions kept from the last run.
pub fn init(app: tauri::AppHandle<Rt>, data_dir: &Path) {
    let file = data_dir.join("booru-sessions.json");
    if let Ok(text) = std::fs::read_to_string(&file) {
        if let Ok(map) = serde_json::from_str::<HashMap<String, Saved>>(&text) {
            let mut s = SESSIONS.lock();
            for (k, v) in map {
                if let Some(b) = Booru::parse(&k) {
                    s.insert(b, (v.cookies, v.user_agent));
                }
            }
        }
    }
    let _ = FILE.set(file);
    let _ = APP.set(app);
}

fn save(s: &HashMap<Booru, (String, String)>) {
    let Some(file) = FILE.get() else { return };
    let map: HashMap<&str, Saved> =
        s.iter().map(|(b, (c, u))| (b.key(), Saved { cookies: c.clone(), user_agent: u.clone() })).collect();
    if let Ok(text) = serde_json::to_string_pretty(&map) {
        let tmp = file.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, file);
        }
    }
}

/// The cookies and User-Agent to send to this booru, after the user passed
/// its browser check.
pub fn session(b: Booru) -> Option<(String, String)> {
    SESSIONS.lock().get(&b).cloned()
}

/// The booru asked for its browser check again: the cookies no longer do.
pub fn forget(b: Booru) {
    let mut s = SESSIONS.lock();
    if s.remove(&b).is_some() {
        save(&s);
    }
}

/// Cookies the booru set in an answer (a renewed clearance or session):
/// kept in its session.
pub fn update_cookies(b: Booru, headers: &reqwest::header::HeaderMap) {
    let set: Vec<&str> = headers.get_all(reqwest::header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()).collect();
    if set.is_empty() {
        return;
    }
    let mut s = SESSIONS.lock();
    let Some((cookies, _)) = s.get_mut(&b) else { return };
    let mut jar: Vec<(String, String)> = cookies
        .split("; ")
        .filter_map(|c| c.split_once('=').map(|(n, v)| (n.to_string(), v.to_string())))
        .collect();
    let mut changed = false;
    for line in set {
        let mut parts = line.split(';');
        let Some((name, value)) = parts.next().and_then(|p| p.trim().split_once('=')) else { continue };
        let gone = parts.any(|a| {
            let a = a.trim().to_ascii_lowercase();
            a == "max-age=0" || a.starts_with("max-age=-") || a.contains("expires=thu, 01 jan 1970")
        });
        let at = jar.iter().position(|(n, _)| n == name);
        match (gone, at) {
            (true, Some(i)) => {
                jar.remove(i);
                changed = true;
            }
            (true, None) => {}
            (false, Some(i)) if jar[i].1 != value => {
                jar[i].1 = value.to_string();
                changed = true;
            }
            (false, Some(_)) => {}
            (false, None) => {
                jar.push((name.to_string(), value.to_string()));
                changed = true;
            }
        }
    }
    if changed {
        *cookies = jar.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("; ");
        save(&s);
    }
}

/// The booru's browser check came back after the user had passed it: open
/// its window again on its own (at most every 10 minutes per booru).
pub fn reopen(b: Booru) {
    {
        let mut r = REOPENED.lock();
        if r.get(&b).is_some_and(|t| t.elapsed() < Duration::from_secs(10 * 60)) {
            return;
        }
        r.insert(b, Instant::now());
    }
    let Some(app) = APP.get().cloned() else { return };
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Err(e) = open(&handle, b) {
            log::warn!("{}: opening the browser check again: {e}", b.host());
        }
    });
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
                        let mut s = SESSIONS.lock();
                        s.insert(b, (header, window_user_agent()));
                        save(&s);
                        drop(s);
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
