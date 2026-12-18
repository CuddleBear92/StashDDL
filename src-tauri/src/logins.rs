//! Saved logins: the user name and password of each login the user chose to
//! remember (mirror sites, boorus that log in with a password, file hosts),
//! so the forms are filled in and a session that stops working is renewed
//! on its own. The user is only told when that fails.
//!
//! Passwords are kept in the database (the user's choice) and never written
//! to the log.

use std::collections::HashMap;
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

const RETRY_WAIT: Duration = Duration::from_secs(10 * 60);

type LoginKey = (String, String);
static LOST: Lazy<Mutex<HashMap<LoginKey, Instant>>> = Lazy::new(Default::default);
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
    LOST.lock().entry((kind.to_string(), target.to_string())).or_insert_with(Instant::now);
    WAKE.notify_one();
}

fn transient_status(status: u16) -> bool {
    matches!(status, 408 | 425 | 429 | 500..=599)
}

/// Preserve transient HTTP status before a login endpoint interprets the
/// missing cookie or token as a credential failure.
pub(crate) fn check_temporary_response(site: &str, status: u16) -> Result<()> {
    if transient_status(status) {
        return Err(Error::Api {
            site: site.to_string(),
            status,
            message: "temporary sign-in failure".into(),
        });
    }
    Ok(())
}

fn temporary_failure(e: &Error) -> bool {
    match e {
        Error::Http(e) => e.status().map_or(!e.is_builder(), |s| transient_status(s.as_u16())),
        Error::Api { status, .. } => transient_status(*status),
        Error::Unreachable(_) | Error::SourceLimit { .. } => true,
        _ => false,
    }
}

fn take_ready(queue: &mut HashMap<LoginKey, Instant>, now: Instant) -> Vec<LoginKey> {
    let mut ready = Vec::new();
    queue.retain(|key, due| {
        if *due > now {
            return true;
        }
        ready.push(key.clone());
        false
    });
    ready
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

/// Only an explicit choice changes saved credentials; missing means leave them alone.
pub fn after_login(core: &Core, kind: &str, target: &str, username: &str, password: &str, remember: Option<bool>) -> Result<()> {
    match remember {
        Some(true) => save(core, kind, target, username, password),
        Some(false) => forget(core, kind, target),
        None => Ok(()),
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
            if temporary_failure(&e) {
                // No credential error or long hold. An unrelated wake or a
                // repeated "lost" event must not trigger another attempt yet.
                LOST.lock().insert(key, Instant::now() + RETRY_WAIT);
                return Ok(false);
            }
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
            let _ = tokio::time::timeout(RETRY_WAIT, WAKE.notified()).await;
            if core.http.network.is_paused() { continue; }
            let lost = take_ready(&mut LOST.lock(), Instant::now());
            for (kind, target) in lost {
                let result = match core.http.network.enter() {
                    Ok(mut network) => network.run(renew(&core, &kind, &target)).await
                        .unwrap_or(Err(crate::error::Error::NetworkPaused)),
                    Err(_) => Err(crate::error::Error::NetworkPaused),
                };
                if matches!(&result, Err(crate::error::Error::NetworkPaused)) {
                    LOST.lock().entry((kind, target)).or_insert_with(Instant::now);
                    continue;
                }
                if let Err(e) = result {
                    log::warn!("renewing the {kind} login {target}: {e}");
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_status_is_not_a_password_refusal() {
        for status in [408, 425, 429, 500, 502, 503, 504, 599] {
            let error = check_temporary_response("test", status).unwrap_err();
            assert!(temporary_failure(&error));
        }
        for status in [200, 302, 400, 401, 403, 404] {
            assert!(check_temporary_response("test", status).is_ok());
        }
        assert!(!temporary_failure(&Error::Unauthorized("test".into())));
        assert!(temporary_failure(&Error::Unreachable("test".into())));
        assert!(temporary_failure(&Error::source_limit(Some(900), "test")));
    }

    #[test]
    fn unrelated_wakes_do_not_pull_a_delayed_login_forward() {
        let now = Instant::now();
        let waiting = (SITE.to_string(), "waiting".to_string());
        let ready = (SITE.to_string(), "ready".to_string());
        let mut queue = HashMap::from([(waiting.clone(), now + RETRY_WAIT), (ready.clone(), now)]);
        // A repeated notification uses the same insert rule as lost().
        queue.entry(waiting.clone()).or_insert(now);
        assert_eq!(take_ready(&mut queue, now), vec![ready]);
        assert!(take_ready(&mut queue, now + RETRY_WAIT - Duration::from_secs(1)).is_empty());
        assert_eq!(take_ready(&mut queue, now + RETRY_WAIT), vec![waiting]);
        assert!(queue.is_empty());
    }
}
