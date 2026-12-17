//! Saved logins: the user name and password of each login the user chose to
//! remember (mirror sites, boorus that log in with a password, file hosts),
//! so the forms are filled in and a session that stops working is renewed
//! on its own. The user is only told when that fails.
//!
//! Passwords are kept in the database (the user's choice) and never written
//! to the log.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock as Lazy};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;
use tauri::Emitter;
use tokio::sync::Notify;

use crate::core::Core;
use crate::db::now;
use crate::error::{Error, Result};

pub const SITE: &str = "site";
pub const HOST: &str = "host";
pub const BOORU: &str = "booru";

/// After a failed login with the saved password, it isn't tried again for
/// this long (unless the password is saved again): no locked accounts.
const FAILED_WAIT: i64 = 6 * 60 * 60;
/// A login renewed this recently isn't renewed again (a site that keeps
/// refusing the new session too).
const RENEWED_WAIT: Duration = Duration::from_secs(15 * 60);

static LOST: Lazy<Mutex<HashSet<(String, String)>>> = Lazy::new(Default::default);
static WAKE: Lazy<Notify> = Lazy::new(Notify::new);
static RENEWED: Lazy<Mutex<HashMap<(String, String), Instant>>> = Lazy::new(Default::default);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedLogin {
    pub username: String,
    pub password: String,
    /// The last time the saved password didn't log in, and why.
    pub failed: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginFailed {
    pub kind: String,
    pub target: String,
    pub label: String,
    pub error: String,
}

/// A session stopped working (a 401, a booru that shows it logged out, a
/// MEGA session that ended): log in again with the saved password, if any.
pub fn lost(kind: &str, target: &str) {
    LOST.lock().insert((kind.to_string(), target.to_string()));
    WAKE.notify_one();
}

pub fn save(core: &Core, kind: &str, target: &str, username: &str, password: &str) -> Result<()> {
    core.db.conn()?.execute(
        "INSERT INTO saved_logins (kind, target, username, password, saved_at, failed_at, error)
         VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL)
         ON CONFLICT(kind, target) DO UPDATE SET username = excluded.username, password = excluded.password,
           saved_at = excluded.saved_at, failed_at = NULL, error = NULL",
        params![kind, target, username, password, now()],
    )?;
    Ok(())
}

pub fn forget(core: &Core, kind: &str, target: &str) -> Result<()> {
    core.db
        .conn()?
        .execute("DELETE FROM saved_logins WHERE kind = ?1 AND target = ?2", params![kind, target])?;
    Ok(())
}

/// Save or forget after a login the user made (remember: the form's box).
pub fn after_login(core: &Core, kind: &str, target: &str, username: &str, password: &str, remember: bool) -> Result<()> {
    if remember {
        save(core, kind, target, username, password)
    } else {
        forget(core, kind, target)
    }
}

pub fn get(core: &Core, kind: &str, target: &str) -> Result<Option<SavedLogin>> {
    Ok(core
        .db
        .conn()?
        .query_row(
            "SELECT username, password, error FROM saved_logins WHERE kind = ?1 AND target = ?2",
            params![kind, target],
            |r| Ok(SavedLogin { username: r.get(0)?, password: r.get(1)?, failed: r.get(2)? }),
        )
        .optional()?)
}

fn label(kind: &str, target: &str) -> String {
    match kind {
        SITE => crate::sites::SiteId::parse(target).map(|s| s.label().to_string()).unwrap_or_else(|_| target.to_string()),
        BOORU => crate::boorus::Booru::parse(target).map(|b| b.label().to_string()).unwrap_or_else(|| target.to_string()),
        _ => match target {
            crate::external::MEGA => "MEGA".to_string(),
            _ => target.to_string(),
        },
    }
}

/// Whether the user is (meant to be) logged in there: logging out stops the
/// renewing, the saved password stays for the form.
fn still_wanted(core: &Core, kind: &str, target: &str) -> Result<bool> {
    let conn = core.db.conn()?;
    Ok(match kind {
        SITE => conn
            .query_row("SELECT 1 FROM accounts WHERE site = ?1", [target], |_| Ok(()))
            .optional()?
            .is_some(),
        HOST => conn
            .query_row("SELECT 1 FROM host_accounts WHERE host = ?1", [target], |_| Ok(()))
            .optional()?
            .is_some(),
        BOORU => crate::boorus::Booru::parse(target).is_some_and(|b| {
            let a = core.settings().boorus.account(b);
            a.enabled && !a.user.is_empty() && !a.api_key.is_empty()
        }),
        _ => false,
    })
}

/// Log in again with the saved password.
async fn renew(core: &Arc<Core>, kind: &str, target: &str) -> Result<bool> {
    let Some(saved) = get(core, kind, target)? else { return Ok(false) };
    if !still_wanted(core, kind, target)? {
        return Ok(false);
    }
    let failed_at: Option<i64> = core
        .db
        .conn()?
        .query_row(
            "SELECT failed_at FROM saved_logins WHERE kind = ?1 AND target = ?2",
            params![kind, target],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if failed_at.is_some_and(|t| now() - t < FAILED_WAIT) {
        return Ok(false);
    }
    let key = (kind.to_string(), target.to_string());
    if RENEWED.lock().get(&key).is_some_and(|t| t.elapsed() < RENEWED_WAIT) {
        return Ok(false);
    }
    let result: Result<()> = match kind {
        SITE => {
            let site = crate::sites::SiteId::parse(target)?;
            core.login(site, &saved.username, &saved.password).await
        }
        HOST => core.host_login(target, &saved.username, &saved.password, None).await,
        BOORU => {
            let b = crate::boorus::Booru::parse(target).ok_or_else(|| Error::other("unknown booru"))?;
            match crate::boorus::booru_login(&core.http, b, &saved.username, &saved.password).await {
                Ok(session) => {
                    let mut s = core.settings();
                    if let Some(a) = s.boorus.sites.get_mut(b.key()) {
                        a.user = saved.username.clone();
                        a.api_key = session;
                    }
                    core.update_settings(s).map(|_| ())
                }
                Err(e) => Err(e),
            }
        }
        _ => return Ok(false),
    };
    let name = label(kind, target);
    match result {
        Ok(()) => {
            RENEWED.lock().insert(key, Instant::now());
            log::info!("logged in to {name} again with the saved password");
            let _ = core.app.emit("logins-changed", serde_json::json!({ "kind": kind, "target": target }));
            Ok(true)
        }
        Err(Error::NetworkPaused) => Err(Error::NetworkPaused),
        Err(e) => {
            let error = e.to_string();
            log::warn!("logging in to {name} again with the saved password failed: {error}");
            core.db.conn()?.execute(
                "UPDATE saved_logins SET failed_at = ?3, error = ?4 WHERE kind = ?1 AND target = ?2",
                params![kind, target, now(), error],
            )?;
            let _ = core.app.emit(
                "login-failed",
                LoginFailed { kind: kind.to_string(), target: target.to_string(), label: name, error },
            );
            Ok(false)
        }
    }
}

pub(crate) fn wake_pending() {
    WAKE.notify_one();
}

/// Renews the logins whose sessions were found to have stopped working.
pub fn spawn(core: Arc<Core>) {
    tauri::async_runtime::spawn(async move {
        loop {
            let _ = tokio::time::timeout(Duration::from_secs(10 * 60), WAKE.notified()).await;
            if core.http.network.is_paused() { continue; }
            let lost: Vec<(String, String)> = LOST.lock().drain().collect();
            for (kind, target) in lost {
                let result = match core.http.network.enter() {
                    Ok(mut network) => network.run(renew(&core, &kind, &target)).await
                        .unwrap_or(Err(crate::error::Error::NetworkPaused)),
                    Err(_) => Err(crate::error::Error::NetworkPaused),
                };
                if matches!(&result, Err(crate::error::Error::NetworkPaused)) {
                    LOST.lock().insert((kind, target));
                    continue;
                }
                if let Err(e) = result {
                    log::warn!("renewing the {kind} login {target}: {e}");
                }
            }
        }
    });
}
