//! One-shot offline rollback backup before a verified staged update.
//! This starts after the singleton gate, before normal Core or workers.
use std::{
    fs,
    io::Write,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc,
    },
};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::{
    activity, backup,
    core::{Core, Rt},
    db::Db,
    error::{Error, Result},
    updates::{self, UpdateKind},
};

const REQUEST: &str = ".update-backup-request.json";
const PAYLOAD: &str = ".update-backup-payload";
const DEFERRED: &str = ".update-backup-deferred";

#[derive(Serialize, Deserialize)]
struct Request {
    from: String,
    version: String,
    signature: String,
    bytes: u64,
    kind: UpdateKind,
    testing: bool,
    quiet: bool,
    force: bool,
    sanitize: bool,
    keep: u32,
    threads: u32,
}

/// Stage only the signed package and its exact release identity. No account,
/// proxy credentials, paths or arbitrary download URLs go into the marker.
pub(crate) fn stage(
    app: &AppHandle<Rt>,
    core: &Core,
    version: &str,
    signature: &str,
    bytes: &[u8],
    kind: UpdateKind,
) -> Result<bool> {
    let settings = core.settings();
    if !settings.update_backups {
        return Ok(false);
    }
    if core.update_gate.cancel.load(SeqCst) {
        return Err(Error::other("update cancelled"));
    }
    let quiet = !crate::tray::in_use(app);
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    let req = Request {
        from: app.package_info().version.to_string(),
        version: version.to_owned(),
        signature: signature.to_owned(),
        bytes: bytes.len() as u64,
        kind,
        testing: settings.update_channel == "testing",
        quiet,
        force: core.update_gate.force.load(SeqCst),
        sanitize: settings.update_backups_sanitize,
        keep: settings.update_backups_keep,
        threads: if quiet { (cores / 2).max(1) } else { cores },
    };
    save_request(&core.dirs.data, &req, bytes)?;
    crate::window_state::flush(app);
    if quiet {
        crate::tray::start_next_in_tray();
    }
    app.request_restart();
    Ok(true)
}

fn save_request(data: &Path, req: &Request, bytes: &[u8]) -> Result<()> {
    if data.join(REQUEST).try_exists()? || data.join(PAYLOAD).try_exists()? {
        return Err(Error::other(
            "A staged update already exists. Restart Argonaut to clear it.",
        ));
    }
    let mut payload = tempfile::NamedTempFile::new_in(data)?;
    payload.write_all(bytes)?;
    payload.as_file().sync_all()?;
    payload
        .persist_noclobber(data.join(PAYLOAD))
        .map_err(|e| e.error)?;
    let result = (|| -> Result<()> {
        // If this maintenance boot is cancelled, crashes or fails, do not
        // automatically restart the same update repeatedly. Manual install
        // remains available, and another version can update normally.
        let mut deferred = tempfile::NamedTempFile::new_in(data)?;
        write!(deferred, "{}|{}", req.from, req.version)?;
        deferred.as_file().sync_all()?;
        deferred.persist(data.join(DEFERRED)).map_err(|e| e.error)?;
        let mut marker = tempfile::NamedTempFile::new_in(data)?;
        serde_json::to_writer(marker.as_file_mut(), req)?;
        marker.as_file().sync_all()?;
        marker
            .persist_noclobber(data.join(REQUEST))
            .map_err(|e| e.error)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(data.join(PAYLOAD));
    }
    result
}

pub(crate) fn deferred(data: &Path, from: &str, version: &str) -> bool {
    fs::read_to_string(data.join(DEFERRED)).is_ok_and(|value| value == format!("{from}|{version}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Backup,
    Skip,
    Cancel,
    Installing,
}

pub(crate) struct Session {
    choice: parking_lot::Mutex<Choice>,
    stop: Arc<AtomicBool>,
    pub(crate) error: parking_lot::Mutex<Option<String>>,
    pub(crate) sanitize: bool,
}

impl Session {
    fn new(sanitize: bool) -> Self {
        Self {
            choice: parking_lot::Mutex::new(Choice::Backup),
            stop: Arc::new(AtomicBool::new(false)),
            error: parking_lot::Mutex::new(None),
            sanitize,
        }
    }

    pub(crate) fn can_choose(&self) -> bool {
        matches!(*self.choice.lock(), Choice::Backup | Choice::Skip) && self.error.lock().is_none()
    }

    fn choose(&self, skip: bool) -> bool {
        let mut choice = self.choice.lock();
        if !matches!(*choice, Choice::Backup | Choice::Skip) || self.error.lock().is_some() {
            return false;
        }
        *choice = if skip { Choice::Skip } else { Choice::Cancel };
        self.stop.store(true, SeqCst);
        true
    }

    fn finish_backup(&self, result: Result<()>, force: bool) -> Result<bool> {
        let mut choice = self.choice.lock();
        match *choice {
            Choice::Cancel => Ok(false),
            Choice::Skip => {
                *choice = Choice::Installing;
                Ok(true)
            }
            Choice::Backup if force || result.is_ok() => {
                if let Err(e) = result {
                    log::warn!("Local backup failed; installing as explicitly requested: {e}");
                }
                *choice = Choice::Installing;
                Ok(true)
            }
            _ => result.map(|_| false),
        }
    }
}

#[tauri::command]
pub fn update_maintenance_choose(app: AppHandle<Rt>, skip: bool) -> bool {
    app.try_state::<Session>().is_some_and(|s| s.choose(skip))
}

pub(crate) fn start(app: &AppHandle<Rt>, data: &Path, portable: bool) -> Result<bool> {
    let path = data.join(REQUEST);
    let file = match fs::read(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // A crash between the payload and marker leaves only our staged file.
            let _ = fs::remove_file(data.join(PAYLOAD));
            return Ok(false);
        }
        Err(e) => return Err(e.into()),
    };
    // Consume once, even if the staged data is corrupt or installation fails.
    fs::remove_file(&path)?;
    let req: Result<Request> =
        serde_json::from_slice(&file).map_err(|_| Error::other("Invalid staged update request."));
    app.manage(Session::new(req.as_ref().is_ok_and(|r| r.sanitize)));
    if !req.as_ref().is_ok_and(|r| r.quiet) {
        crate::tray::show_main(app);
    }
    let data = data.to_owned();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = match req {
            Ok(req) => perform(&app, &data, portable, req).await,
            Err(e) => Err(e),
        };
        let _ = fs::remove_file(data.join(PAYLOAD));
        if let Err(e) = result {
            log::warn!("Offline update stopped: {e}");
            *app.state::<Session>().error.lock() = Some(e.to_string());
            crate::tray::show_main(&app);
        }
    });
    Ok(true)
}

fn validate(req: &Request, current: &semver::Version, portable: bool) -> Result<semver::Version> {
    let version = semver::Version::parse(&req.version)
        .map_err(|_| Error::other("Invalid staged update version."))?;
    if req.from != current.to_string()
        || version == *current
        || (version < *current && (req.testing || !updates::is_testing_build()))
        || !version.pre.is_empty()
        || !version.build.is_empty()
        || req.kind != updates::kind(portable)
        || req.kind == UpdateKind::Manual
        || !(1..=50).contains(&req.keep)
        || req.threads == 0
    {
        return Err(Error::other(
            "The staged update no longer matches this installation.",
        ));
    }
    Ok(version)
}

/// Recover the existing proxy policy without loading or starting Core. No
/// credential values are persisted in the staged request or emitted to UI.
fn saved_proxy(data: &Path) -> Result<crate::settings::ProxySettings> {
    use rusqlite::OptionalExtension;
    let live = data.join(crate::storage::DB_FILE);
    let conn =
        rusqlite::Connection::open_with_flags(&live, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let json: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE key='app'", [], |row| {
            row.get(0)
        })
        .optional()?;
    drop(conn);
    let mut proxy = match json {
        Some(json) => {
            let settings: serde_json::Value = serde_json::from_str(&json)
                .map_err(|_| Error::other("Cannot read the existing proxy settings."))?;
            match settings.get("proxy") {
                Some(value) => serde_json::from_value(value.clone())
                    .map_err(|_| Error::other("Cannot read the existing proxy settings."))?,
                None => crate::settings::ProxySettings::default(),
            }
        }
        None => crate::settings::ProxySettings::default(),
    };
    // System/direct modes require no pooled connections or credential access.
    if proxy.mode == "manual" {
        let db = Db::open_for_maintenance(&live)?;
        proxy.restore_password(&db);
        if proxy.password_saved && proxy.password.is_empty() {
            return Err(Error::other(
                "Could not restore the saved proxy credentials.",
            ));
        }
    }
    Ok(proxy)
}

async fn perform(app: &AppHandle<Rt>, data: &Path, portable: bool, req: Request) -> Result<()> {
    let job = activity::start("db-backup", "Preparing update rollback backup");
    job.detail("Checking the staged update");
    let version = validate(&req, &app.package_info().version, portable)?;
    let payload = data.join(PAYLOAD);
    if fs::metadata(&payload)?.len() != req.bytes {
        return Err(Error::other("The staged update is incomplete."));
    }
    let bytes = fs::read(&payload)?;
    updates::verify_signature(&bytes, &req.signature, &updates::pubkey()?)?;
    let installer = if req.kind == UpdateKind::Installer {
        // Only exact metadata is fetched. The package is already downloaded
        // and checked; the existing updater will verify it again at install.
        let proxy = saved_proxy(data)?;
        let update =
            updates::staged_installer(app, version, req.testing, req.quiet, &proxy).await?;
        if update.version != req.version || update.signature != req.signature {
            return Err(Error::other(
                "The published release no longer matches the staged update.",
            ));
        }
        Some(update)
    } else {
        None
    };
    // Remove only our already verified payload. If installation fails the
    // previous client remains runnable and a new update can be downloaded.
    fs::remove_file(&payload)?;
    let session = app.state::<Session>();
    let stop = session.stop.clone();
    let data = data.to_owned();
    let from = req.from.clone();
    let keep = req.keep as usize;
    let threads = req.threads;
    let sanitize = req.sanitize;
    let result = tauri::async_runtime::spawn_blocking(move || {
        job.detail(if sanitize {
            "Creating sanitized database copy"
        } else {
            "Checkpointing and compressing database"
        });
        job.progress(0, 100);
        backup::create_cold(
            &data,
            &from,
            keep,
            threads,
            sanitize,
            |pct| {
                if pct >= 85 {
                    job.detail("Verifying archive checksum");
                } else if sanitize && pct >= 40 {
                    job.detail("Compressing sanitized copy");
                }
                job.progress(pct.into(), 100);
            },
            stop,
        )
        .map(|_| ())
    })
    .await
    .map_err(|e| Error::other(e.to_string()))?;
    if !session.finish_backup(result, req.force)? {
        app.request_restart();
        return Ok(());
    }
    let job = activity::start("db-backup", "Installing verified update");
    job.detail("Installing update");
    crate::window_state::flush(app);
    if !crate::tray::in_use(app) {
        crate::tray::start_next_in_tray();
    }
    match installer {
        Some(update) => {
            update
                .install(bytes)
                .map_err(|e| Error::other(format!("Update failed: {e}")))?;
            app.restart();
        }
        None => updates::swap_portable(app, &req.version, &bytes)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_payload_and_marker_are_local_and_defer_only_the_same_update() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let req = Request {
            from: "0.2.549".into(),
            version: "0.2.550".into(),
            signature: "fixture".into(),
            bytes: 7,
            kind: UpdateKind::Installer,
            testing: true,
            quiet: false,
            force: false,
            sanitize: false,
            keep: 5,
            threads: 1,
        };
        save_request(data, &req, b"fixture").unwrap();
        assert_eq!(fs::read(data.join(PAYLOAD)).unwrap(), b"fixture");
        assert!(save_request(data, &req, b"other").is_err());
        assert_eq!(fs::read(data.join(PAYLOAD)).unwrap(), b"fixture");
        assert!(deferred(data, "0.2.549", "0.2.550"));
        assert!(!deferred(data, "0.2.549", "0.2.551"));
        assert!(!deferred(data, "0.2.550", "0.2.549"));
    }

    #[test]
    fn maintenance_choices_stop_only_the_current_backup() {
        let s = Session::new(false);
        assert!(s.choose(true));
        assert!(s.stop.load(SeqCst));
        assert!(s
            .finish_backup(Err(Error::other("skipped")), false)
            .unwrap());
        assert!(!s.choose(false));
        let next = Session::new(false);
        assert!(next.choose(false));
        assert!(!next.finish_backup(Ok(()), true).unwrap());
        assert!(Session::new(false)
            .finish_backup(Err(Error::other("disk full")), false)
            .is_err());
    }
}
