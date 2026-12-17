//! A booru behind a browser check (bot protection): the user passes the
//! check themselves in a window with the site's real page, and the booru's
//! requests then go with that window's cookies and User-Agent (the check's
//! clearance is tied to both) until they stop working.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use parking_lot::Mutex;
use tauri::webview::PageLoadEvent;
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

/// A booru the user has passed a browser check for (this run or a kept
/// session), or one known to have one.
pub fn behind_check(b: Booru) -> bool {
    b.def().browser_check || SESSIONS.lock().contains_key(&b) || EVER.lock().contains(&b)
}

/// Boorus passed a check for while the app runs (kept after `forget`).
static EVER: LazyLock<Mutex<std::collections::HashSet<Booru>>> = LazyLock::new(Default::default);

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
        if let Err(e) = open(&handle, b, true) {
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
/// How long a window opened on its own gets to pass the check by itself
/// before the user is told it needs them (a captcha to solve).
const QUIET_FOR: Duration = Duration::from_secs(12);

/// `quiet`: opened on its own: hidden and never focused (the user may be
/// in a game). If the check doesn't pass by itself, it stays hidden: the
/// app shows a notice, and the booru waits until the user opens it.
pub fn open(app: &tauri::AppHandle<Rt>, b: Booru, quiet: bool) -> Result<()> {
    if app.state::<Arc<crate::core::Core>>().http.network.is_paused() {
        return Err(Error::NetworkPaused);
    }
    // Opened by the user: inside the main window.
    if !quiet {
        return open_overlay(app, b);
    }
    let label = label(b);
    if let Some(w) = app.get_webview_window(&label) {
        // Already open (maybe hidden): asked for by the user, it shows.
        if !quiet {
            let _ = w.show();
            let _ = w.set_focus();
        }
        return Ok(());
    }
    let url: tauri::Url = format!("https://{}/", b.host())
        .parse()
        .map_err(|_| Error::other("bad booru address"))?;
    // Set once the window's cookies are kept and it is going.
    let finished = Arc::new(AtomicBool::new(false));
    // A test request is running (pages can finish loading in a row).
    let probing = Arc::new(AtomicBool::new(false));
    let (app2, url2, fin2) = (app.clone(), url.clone(), finished.clone());
    let network = app.state::<Arc<crate::core::Core>>().http.network.clone();
    let w = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(url.clone()))
        .on_navigation(move |_| !network.is_paused())
        .title(format!("{} — pass the browser check; this window closes when it's done", b.def().label))
        .inner_size(1000.0, 760.0)
        .visible(!quiet)
        .focused(!quiet)
        .user_agent(&window_user_agent())
        // Each page that finishes loading: does the booru answer with these
        // cookies now? Then the check is passed: keep them and close.
        .on_page_load(move |win, payload| {
            if payload.event() != PageLoadEvent::Finished || fin2.load(Ordering::SeqCst) || probing.swap(true, Ordering::SeqCst) {
                return;
            }
            let (app, url, fin, probing) = (app2.clone(), url2.clone(), fin2.clone(), probing.clone());
            std::thread::spawn(move || {
                let header = cookie_header(&win, &url);
                let passed = header.as_deref().is_some_and(|h| tauri::async_runtime::block_on(passes(&app, b, h)));
                probing.store(false, Ordering::SeqCst);
                if passed && !fin.swap(true, Ordering::SeqCst) {
                    log::info!("{}: browser check passed; closing its window", b.host());
                    finish(&app, &win, &url, b);
                }
            });
        })
        .build()
        .map_err(|e| Error::other(format!("could not open the window: {e}")))?;
    if quiet {
        let (win, fin) = (w.clone(), finished.clone());
        std::thread::spawn(move || {
            std::thread::sleep(QUIET_FOR);
            if !fin.load(Ordering::SeqCst) {
                log::info!("{}: browser check didn't pass by itself; waiting for the user", b.host());
                crate::boorus::wait_for_check(b);
                let _ = win.emit("booru-check-waiting", b.key());
            }
        });
    }
    let win = w.clone();
    let app = app.clone();
    w.on_window_event(move |e| {
        if let WindowEvent::CloseRequested { api, .. } = e {
            if finished.load(Ordering::SeqCst) {
                return;
            }
            // Read the cookies before the window goes (off this thread:
            // reading them here can deadlock on Windows).
            api.prevent_close();
            let (win, app, url, fin) = (win.clone(), app.clone(), url.clone(), finished.clone());
            std::thread::spawn(move || {
                if !fin.swap(true, Ordering::SeqCst) {
                    finish(&app, &win, &url, b);
                }
            });
        }
    });
    Ok(())
}

/// The check's own window (in the background) or its view inside the main
/// window.
trait CheckView {
    fn cookies(&self, url: &tauri::Url) -> tauri::Result<Vec<tauri::webview::Cookie<'static>>>;
    fn gone(&self);
}

impl CheckView for tauri::WebviewWindow<Rt> {
    fn cookies(&self, url: &tauri::Url) -> tauri::Result<Vec<tauri::webview::Cookie<'static>>> {
        self.cookies_for_url(url.clone())
    }
    fn gone(&self) {
        let _ = self.destroy();
    }
}

impl CheckView for tauri::Webview<Rt> {
    fn cookies(&self, url: &tauri::Url) -> tauri::Result<Vec<tauri::webview::Cookie<'static>>> {
        self.cookies_for_url(url.clone())
    }
    fn gone(&self) {
        let _ = self.close();
    }
}

/// The open check view inside the main window: its booru, and whether it
/// is done.
static OVERLAY: LazyLock<Mutex<Option<(Booru, Arc<AtomicBool>)>>> = LazyLock::new(Default::default);
const OVERLAY_LABEL: &str = "booru-check-overlay";

#[derive(Clone, Serialize)]
struct OverlayShown {
    key: String,
    label: String,
}

/// The booru's check as a view inside the main window; the app draws its
/// frame and tells where it goes (`overlay_bounds`).
fn open_overlay(app: &tauri::AppHandle<Rt>, b: Booru) -> Result<()> {
    let shown = OverlayShown { key: b.key().to_string(), label: b.def().label.to_string() };
    if let Some((open_b, _)) = *OVERLAY.lock() {
        if open_b == b && app.get_webview(OVERLAY_LABEL).is_some() {
            let _ = app.emit("booru-check-overlay", shown);
            return Ok(());
        }
    }
    // Another booru's view is open: it goes first (its cookies kept).
    close_overlay(app, false);
    // The same check in a background window gives way (the cookies are
    // shared, so nothing it got is lost).
    if let Some(w) = app.get_webview_window(&label(b)) {
        let _ = w.destroy();
    }
    let main = app.get_window("main").ok_or_else(|| Error::other("no main window"))?;
    let url: tauri::Url = format!("https://{}/", b.host())
        .parse()
        .map_err(|_| Error::other("bad booru address"))?;
    let finished = Arc::new(AtomicBool::new(false));
    let probing = Arc::new(AtomicBool::new(false));
    let (app2, url2, fin2) = (app.clone(), url.clone(), finished.clone());
    let network = app.state::<Arc<crate::core::Core>>().http.network.clone();
    let builder = tauri::webview::WebviewBuilder::new(OVERLAY_LABEL, WebviewUrl::External(url))
        .on_navigation(move |_| !network.is_paused())
        .user_agent(&window_user_agent())
        .on_page_load(move |view, payload| {
            if payload.event() != PageLoadEvent::Finished || fin2.load(Ordering::SeqCst) || probing.swap(true, Ordering::SeqCst) {
                return;
            }
            let (app, url, fin, probing) = (app2.clone(), url2.clone(), fin2.clone(), probing.clone());
            std::thread::spawn(move || {
                let header = cookie_header(&view, &url);
                let passed = header.as_deref().is_some_and(|h| tauri::async_runtime::block_on(passes(&app, b, h)));
                probing.store(false, Ordering::SeqCst);
                if passed && !fin.swap(true, Ordering::SeqCst) {
                    log::info!("{}: browser check passed; closing its view", b.host());
                    OVERLAY.lock().take();
                    finish(&app, &view, &url, b);
                }
            });
        });
    // Placed once the app has drawn its frame.
    main.add_child(builder, tauri::LogicalPosition::new(-4000.0, 0.0), tauri::LogicalSize::new(800.0, 600.0))
        .map_err(|e| Error::other(format!("could not open the browser check: {e}")))?;
    *OVERLAY.lock() = Some((b, finished));
    let _ = app.emit("booru-check-overlay", shown);
    Ok(())
}

/// Where the check view goes in the main window (CSS pixels).
pub fn overlay_bounds(app: &tauri::AppHandle<Rt>, x: f64, y: f64, w: f64, h: f64) -> Result<()> {
    let view = app.get_webview(OVERLAY_LABEL).ok_or_else(|| Error::other("no browser check is open"))?;
    view.set_position(tauri::LogicalPosition::new(x, y)).map_err(|e| Error::other(e.to_string()))?;
    view.set_size(tauri::LogicalSize::new(w.max(1.0), h.max(1.0))).map_err(|e| Error::other(e.to_string()))?;
    let _ = view.set_focus();
    Ok(())
}

/// Close the check view, keeping its cookies (off the calling thread:
/// reading them on the main thread can deadlock on Windows).
pub fn close_overlay(app: &tauri::AppHandle<Rt>, wait: bool) {
    let Some((b, fin)) = OVERLAY.lock().take() else { return };
    let Some(view) = app.get_webview(OVERLAY_LABEL) else { return };
    if fin.swap(true, Ordering::SeqCst) {
        return;
    }
    let url: tauri::Url = match format!("https://{}/", b.host()).parse() {
        Ok(u) => u,
        Err(_) => return view.gone(),
    };
    let app = app.clone();
    let job = std::thread::spawn(move || finish(&app, &view, &url, b));
    if wait {
        let _ = job.join();
    }
}

/// Close remote browser views before the paused indicator is final.
pub(crate) fn close_for_network_pause(app: &tauri::AppHandle<Rt>) -> Result<()> {
    if let Some((_, finished)) = OVERLAY.lock().take() {
        finished.store(true, Ordering::SeqCst);
    }
    let mut error = None;
    if let Some(view) = app.get_webview(OVERLAY_LABEL) {
        if let Err(e) = view.close() {
            error = Some(e);
        }
    }
    for (label, window) in app.webview_windows() {
        if label.starts_with("booru-check-") {
            if let Err(e) = window.destroy() {
                error = Some(e);
            }
        }
    }
    let _ = app.emit("booru-check-overlay-closed", ());
    error.map_or(Ok(()), |e| Err(Error::other(e.to_string())))
}

/// The window's cookies for the booru, as a Cookie header.
fn cookie_header(win: &impl CheckView, url: &tauri::Url) -> Option<String> {
    match win.cookies(url) {
        Ok(list) if !list.is_empty() => {
            Some(list.iter().map(|c| format!("{}={}", c.name(), c.value())).collect::<Vec<_>>().join("; "))
        }
        Ok(_) => None,
        Err(e) => {
            log::warn!("{}: reading the check window's cookies: {e}", url.host_str().unwrap_or_default());
            None
        }
    }
}

/// Whether the booru answers with these cookies (no bot check): one
/// request, to its API where it has one.
async fn passes(app: &tauri::AppHandle<Rt>, b: Booru, cookies: &str) -> bool {
    let core = app.state::<Arc<crate::core::Core>>();
    let url = match b.family() {
        crate::boorus::Family::Danbooru => format!("https://{}/posts.json?limit=1", b.host()),
        _ => format!("https://{}/", b.host()),
    };
    let req = core
        .http
        .client()
        .get(&url)
        .header(reqwest::header::USER_AGENT, window_user_agent())
        .header(reqwest::header::COOKIE, cookies)
        .timeout(Duration::from_secs(20));
    let Ok(res) = core.http.send(req).await else {
        return false;
    };
    let status = res.status().as_u16();
    let body = res.text().await.unwrap_or_default();
    !matches!(status, 403 | 429 | 503) && !crate::boorus::bot_check(&body)
}

/// Keep the window's cookies for the booru, tell the app, close the window.
fn finish(app: &tauri::AppHandle<Rt>, win: &impl CheckView, url: &tauri::Url, b: Booru) {
    match cookie_header(win, url) {
        Some(header) => {
            log::info!(
                "{}: browser check window done, cookies kept ({})",
                b.host(),
                header.split("; ").filter_map(|c| c.split('=').next()).collect::<Vec<_>>().join(", ")
            );
            EVER.lock().insert(b);
            let mut s = SESSIONS.lock();
            s.insert(b, (header, window_user_agent()));
            save(&s);
            drop(s);
            crate::boorus::stop_resting(b);
        }
        None => log::info!("{}: browser check window closed without cookies", b.host()),
    }
    retry_downloads(app, b);
    let _ = app.emit("booru-check-done", b.key());
    win.gone();
}

/// The booru's downloads that failed (refused while its check was due):
/// queued again.
fn retry_downloads(app: &tauri::AppHandle<Rt>, b: Booru) {
    let core = app.state::<Arc<crate::core::Core>>();
    let host = b.host();
    let n = core.db.conn().map_err(|e| e.to_string()).and_then(|c| {
        c.execute(
            "UPDATE downloads SET status = 'queued', attempts = 0, next_attempt_at = 0
             WHERE status = 'failed' AND (url LIKE ?1 OR url LIKE ?2)",
            [format!("https://{host}/%"), format!("https://%.{host}/%")],
        )
        .map_err(|e| e.to_string())
    });
    match n {
        Ok(n) if n > 0 => {
            log::info!("{host}: {n} failed downloads queued again after the browser check");
            core.dl_wake.notify_one();
        }
        Ok(_) => {}
        Err(e) => log::warn!("{host}: queueing failed downloads again: {e}"),
    }
}
