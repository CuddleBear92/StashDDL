//! Self-update.
//!
//! * Installed builds (NSIS/MSI on Windows, .app on macOS, AppImage on
//!   Linux) use Tauri's signed updater, which reads `latest.json` from the
//!   newest GitHub release.
//! * The portable Windows build replaces its own exe: it downloads
//!   `Argonaut_<v>_x64-portable.exe` (or the legacy name) from the same release,
//!   verifies the minisign signature against the public key embedded in the app, renames
//!   the running exe to `.old`, installs the replacement and relaunches.
//!   A legacy default filename is migrated on a supported upgrade.
//! * .deb/.rpm installs are owned by the system package manager, so they only
//!   get a link to the release page.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use base64::Engine;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use tauri_plugin_updater::UpdaterExt;

use crate::core::{Core, Rt};
use crate::error::{Error, Result};

pub const REPO: &str = "CuddleBear92/StashDDL";

/// Coordination between an update in progress and the download queue.
#[derive(Default)]
pub struct UpdateGate {
    /// An install is in progress (one at a time).
    pub busy: AtomicBool,
    /// Don't start new queue items (running ones finish).
    pub draining: AtomicBool,
    /// "Install now": stop waiting for running downloads.
    pub force: AtomicBool,
    /// "Cancel": give up the update and release the queue.
    pub cancel: AtomicBool,
    /// Downloads are being moved or rearranged: an update waits for that,
    /// even with "Install now" (a restart would leave it half done).
    pub moving: AtomicBool,
    /// Cache exports and individual cache pages or verification units.
    active_work: AtomicUsize,
}

pub(crate) struct UpdateWork<'a>(&'a AtomicUsize);

impl UpdateGate {
    pub(crate) fn begin_work(&self) -> Option<UpdateWork<'_>> {
        if self.draining.load(Ordering::SeqCst) {
            return None;
        }
        self.active_work.fetch_add(1, Ordering::SeqCst);
        let work = UpdateWork(&self.active_work);
        (!self.draining.load(Ordering::SeqCst)).then_some(work)
    }
}

impl Drop for UpdateWork<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum UpdateKind {
    /// Tauri updater installs it.
    Installer,
    /// Portable exe swaps itself.
    Portable,
    /// Download from the release page by hand.
    Manual,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub current_version: String,
    /// Set on test builds (from a feature branch other than
    /// feature/testing), which never update.
    pub channel: Option<String>,
    /// The offered version is older: going back from a testing build to the
    /// stable channel.
    pub downgrade: bool,
    pub available: bool,
    pub version: Option<String>,
    pub notes: Option<String>,
    pub date: Option<String>,
    pub kind: UpdateKind,
    pub release_url: String,
    pub automatic_deferred: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateProgress {
    downloaded: u64,
    total: Option<u64>,
}

pub fn kind(portable: bool) -> UpdateKind {
    if cfg!(target_os = "windows") && portable {
        UpdateKind::Portable
    } else if cfg!(target_os = "linux") && std::env::var_os("APPIMAGE").is_none() {
        UpdateKind::Manual
    } else {
        UpdateKind::Installer
    }
}

/// The test channel this build is from (a feature branch's name), set by
/// the build workflow; None for releases.
pub const CHANNEL: Option<&str> = option_env!("STASHDDL_CHANNEL");

pub fn channel() -> Option<&'static str> {
    CHANNEL.map(|c| c.strip_prefix("feature/").unwrap_or(c)).filter(|c| !c.is_empty())
}

/// A build from feature/testing: it updates on the testing channel.
pub fn is_testing_build() -> bool {
    channel() == Some("testing")
}

/// A test build of another feature branch, which never updates.
fn blocked_channel() -> Option<&'static str> {
    channel().filter(|c| *c != "testing")
}

/// Where each channel's latest.json is: stable reads the newest release,
/// testing the fixed pre-release `testing` (testing builds and releases).
fn feed(testing: bool) -> String {
    if testing {
        format!("https://github.com/{REPO}/releases/download/testing/latest.json")
    } else {
        format!("https://github.com/{REPO}/releases/latest/download/latest.json")
    }
}

/// Is `remote` an update from `current`? Newer, or on the stable channel
/// while running a testing build, any other version (the way back).
fn offered(current: &semver::Version, remote: &semver::Version, testing: bool, testing_build: bool) -> bool {
    remote > current || (!testing && testing_build && remote != current)
}

fn updater(app: &AppHandle<Rt>, testing: bool, selected: Option<semver::Version>) -> Result<tauri_plugin_updater::UpdaterBuilder> {
    let endpoint = match &selected {
        Some(v) => format!("https://github.com/{REPO}/releases/download/v{v}/latest.json"),
        None => feed(testing),
    };
    let url = tauri::Url::parse(&endpoint).map_err(|e| Error::other(e.to_string()))?;
    let testing_build = is_testing_build();
    app.updater_builder()
        .with_proxy_of(app)?
        .endpoints(vec![url])
        // A fresh copy of the feed, not one a proxy or CDN kept.
        .and_then(|b| b.header("Cache-Control", "no-cache"))
        .and_then(|b| b.header("Pragma", "no-cache"))
        .map_err(|e| Error::other(e.to_string()))
        .map(|b| b.version_comparator(move |current, remote| match &selected {
            Some(v) => matches_selected(&current, &remote.version, v),
            None => offered(&current, &remote.version, testing, testing_build),
        }))
}

pub fn release_url(version: &str) -> String {
    format!("https://github.com/{REPO}/releases/tag/v{version}")
}

fn check_error(e: tauri_plugin_updater::Error) -> Error {
    let msg = e.to_string();
    if msg.contains("valid release JSON") {
        Error::other(
            "No update information is published yet (the newest release has no latest.json).",
        )
    } else {
        Error::other(format!("Update check failed: {msg}"))
    }
}

pub async fn check(app: &AppHandle<Rt>, http: &crate::http::Http, portable: bool, testing: bool, data: &std::path::Path) -> Result<UpdateInfo> {
    let current = app.package_info().version.to_string();
    if let Some(ch) = blocked_channel() {
        return Ok(UpdateInfo {
            release_url: format!("https://github.com/{REPO}/releases/latest"),
            current_version: current,
            channel: Some(ch.to_string()),
            downgrade: false,
            available: false,
            version: None,
            notes: None,
            date: None,
            kind: kind(portable),
            automatic_deferred: false,
        });
    }
    let mut network = http.network.enter()?;
    let updater = updater(app, testing, None)?
        .build()
        .map_err(|e| Error::other(e.to_string()))?;
    let update = network.run(updater.check()).await?.map_err(|e| {
        log::warn!("update check ({}): {e}", if testing { "testing" } else { "stable" });
        check_error(e)
    })?;
    log::info!(
        "update check ({}): v{current} running, {}",
        if testing { "testing" } else { "stable" },
        update.as_ref().map(|u| format!("v{} offered", u.version)).unwrap_or_else(|| "nothing newer".into())
    );
    let kind = kind(portable);
    Ok(match update {
        Some(u) => UpdateInfo {
            downgrade: semver::Version::parse(&u.version)
                .ok()
                .zip(semver::Version::parse(&current).ok())
                .is_some_and(|(r, c)| r < c),
            automatic_deferred: crate::update_maintenance::deferred(data, &current, &u.version),
            current_version: current,
            channel: None,
            available: true,
            release_url: release_url(&u.version),
            version: Some(u.version.clone()),
            notes: u.body.clone(),
            date: u.date.map(|d| d.to_string()),
            kind,
        },
        None => UpdateInfo {
            release_url: format!("https://github.com/{REPO}/releases/latest"),
            current_version: current,
            channel: None,
            downgrade: false,
            available: false,
            version: None,
            notes: None,
            date: None,
            kind,
            automatic_deferred: false,
        },
    })
}

/// Download the update, let running downloads finish (without starting new
/// ones), then install and restart.
pub async fn install(app: &AppHandle<Rt>, core: &Arc<Core>, version: Option<&str>) -> Result<()> {
    if let Some(ch) = blocked_channel() {
        return Err(Error::other(format!(
            "This is a test build ({ch}), which doesn't update itself: install a release from GitHub to get back on the normal updates."
        )));
    }
    let selected = version.map(|v| selected_version(&app.package_info().version, v)).transpose()?;
    let gate = &core.update_gate;
    if gate.busy.swap(true, Ordering::SeqCst) {
        return Err(Error::other("an update is already in progress"));
    }
    gate.force.store(false, Ordering::SeqCst);
    gate.cancel.store(false, Ordering::SeqCst);
    let result = install_inner(app, core, selected).await;
    // Only reached when the install didn't restart the app (error/cancel).
    gate.busy.store(false, Ordering::SeqCst);
    gate.draining.store(false, Ordering::SeqCst);
    core.dl_wake.notify_one();
    emit_state(app, "idle", 0);
    result
}

fn matches_selected(current: &semver::Version, remote: &semver::Version, selected: &semver::Version) -> bool {
    remote == selected && remote > current
}

fn selected_version(current: &semver::Version, input: &str) -> Result<semver::Version> {
    let v = semver::Version::parse(input).map_err(|_| Error::other("invalid release version"))?;
    if !v.pre.is_empty() || !v.build.is_empty() || &v <= current {
        return Err(Error::other("choose a release newer than the installed version"));
    }
    Ok(v)
}

async fn install_inner(app: &AppHandle<Rt>, core: &Arc<Core>, selected: Option<semver::Version>) -> Result<()> {
    let portable = core.dirs.portable;
    // Installing while the user is elsewhere (a game, another app): no
    // installer window, and the app comes back hidden in the tray.
    let quiet = !crate::tray::in_use(app);
    let settings = core.settings();
    let testing = settings.update_channel == "testing";
    let mut network = core.http.network.enter()?;
    if let Some(v) = &selected {
        if settings.auto_install_updates {
            return Err(Error::other("turn off automatic installs before choosing a release"));
        }
        if !testing {
            let request = core.http.github_metadata(&format!("https://api.github.com/repos/{REPO}/releases/tags/v{v}"));
            let response = network.run(request.send()).await??.error_for_status()?;
            let release: serde_json::Value = network.run(response.json()).await??;
            if release["prerelease"] != false || release["draft"] != false {
                return Err(Error::other("this release is not on the stable channel"));
            }
        }
    }
    let pinned = selected.is_some();
    let mut builder = updater(app, testing, selected)?;
    if quiet
        && cfg!(windows)
        && tauri::utils::platform::bundle_type() == Some(tauri::utils::config::BundleType::Nsis)
    {
        builder = builder.installer_arg("/S");
    }
    let updater = builder.build().map_err(|e| Error::other(e.to_string()))?;
    let update = network.run(updater.check()).await?
        .map_err(check_error)?
        .ok_or_else(|| Error::other(if pinned {
            "the selected release does not provide a matching update"
        } else {
            "already up to date"
        }))?;
    emit_state(app, "downloading", 0);
    match kind(portable) {
        UpdateKind::Installer => {
            let mut downloaded = 0u64;
            let app2 = app.clone();
            let bytes = network.run(update
                .download(
                    move |chunk, total| {
                        downloaded += chunk as u64;
                        let _ = app2.emit("update-progress", UpdateProgress { downloaded, total });
                    },
                    || {},
                ))
                .await?
                .map_err(|e| Error::other(format!("update download failed: {e}")))?;
            drop(network);
            wait_for_idle(app, core).await?;
            if crate::update_maintenance::stage(app, core, &update.version, &update.signature, &bytes, UpdateKind::Installer)? {
                return Ok(());
            }
            emit_state(app, "installing", 0);
            crate::window_state::flush(app);
            // Decided again: the user may have come back while it waited.
            if !crate::tray::in_use(app) {
                crate::tray::start_next_in_tray();
            }
            update
                .install(bytes)
                .map_err(|e| Error::other(format!("update failed: {e}")))?;
            app.restart();
        }
        UpdateKind::Portable => {
            let (bytes, signature) = network.run(download_portable(app, core, &update.version)).await??;
            drop(network);
            wait_for_idle(app, core).await?;
            if crate::update_maintenance::stage(app, core, &update.version, &signature, &bytes, UpdateKind::Portable)? {
                return Ok(());
            }
            emit_state(app, "installing", 0);
            crate::window_state::flush(app);
            if !crate::tray::in_use(app) {
                crate::tray::start_next_in_tray();
            }
            swap_portable(app, &update.version, &bytes)
        }
        UpdateKind::Manual => Err(Error::other(
            "this build can't update itself; download the new version from the release page",
        )),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateState<'a> {
    /// idle | downloading | waiting | moving | installing
    phase: &'a str,
    /// Downloads still running while waiting.
    active: usize,
}

fn emit_state(app: &AppHandle<Rt>, phase: &str, active: usize) {
    let _ = app.emit("update-state", UpdateState { phase, active });
}

/// Reconstruct only the installer metadata from the exact versioned release;
/// never download a second payload or follow a later channel tip. No Core is
/// running during maintenance, so explicitly restore the saved proxy.
pub(crate) async fn staged_installer(
    app: &AppHandle<Rt>, version: semver::Version, testing: bool, quiet: bool,
    proxy: &crate::settings::ProxySettings,
) -> Result<tauri_plugin_updater::Update> {
    let expected = version.clone();
    let mut builder = updater(app, testing, Some(version))?
        .version_comparator(move |_, release| release.version == expected);
    builder = match (proxy.mode.as_str(), crate::proxy::url(proxy)?) {
        ("manual", Some(url)) => builder.proxy(url),
        ("none", _) => builder.no_proxy(),
        _ => builder,
    };
    if quiet && cfg!(windows)
        && tauri::utils::platform::bundle_type() == Some(tauri::utils::config::BundleType::Nsis) {
        builder = builder.installer_arg("/S");
    }
    builder.build().map_err(|e| Error::other(e.to_string()))?
        .check().await.map_err(check_error)?
        .ok_or_else(|| Error::other("The staged release is no longer available."))
}

/// Back up the database now (Settings → Updates).
pub async fn backup_now(app: &AppHandle<Rt>, core: &Arc<Core>) -> Result<crate::backup::Backup> {
    let version = app.package_info().version.to_string();
    let keep = core.settings().update_backups_keep as usize;
    let cores = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(4);
    let (db, data, app2) = (core.db.clone(), core.dirs.data.clone(), app.clone());
    let path = tokio::task::spawn_blocking(move || {
        crate::backup::create(&db, &data, &version, keep, cores, crate::backup::SavedPasswords::Omit, |p| {
            let _ = app2.emit("backup-progress", p);
        })
    })
    .await
    .map_err(|e| Error::other(e.to_string()))??;
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    crate::backup::list(&core.dirs.data)
        .into_iter()
        .find(|b| b.name == name)
        .ok_or_else(|| Error::other("the backup wasn't found after making it"))
}

/// Finish started cache work, and let downloads finish unless forced.
async fn wait_for_idle(app: &AppHandle<Rt>, core: &Arc<Core>) -> Result<()> {
    let gate = &core.update_gate;
    gate.draining.store(true, Ordering::SeqCst);
    loop {
        if gate.cancel.load(Ordering::SeqCst) {
            return Err(Error::other("update cancelled"));
        }
        if gate.moving.load(Ordering::SeqCst) {
            emit_state(app, "moving", 0);
            tokio::time::sleep(std::time::Duration::from_millis(750)).await;
            continue;
        }
        let active = core.active.lock().len();
        if gate.active_work.load(Ordering::SeqCst) == 0 && (active == 0 || gate.force.load(Ordering::SeqCst)) {
            if active > 0 {
                log::info!("installing update now; {active} download(s) will resume after restart");
            }
            return Ok(());
        }
        emit_state(app, "waiting", active);
        tokio::time::sleep(std::time::Duration::from_millis(750)).await;
    }
}

pub(crate) fn pubkey() -> Result<String> {
    let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json"))?;
    conf.pointer("/plugins/updater/pubkey")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| Error::other("no updater public key configured"))
}

/// Check a minisign signature as produced by `tauri signer sign`: both the key
/// and the `.sig` file are base64-wrapped minisign text.
pub fn verify_signature(data: &[u8], sig_b64: &str, pubkey_b64: &str) -> Result<()> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let decode = |s: &str| -> Result<String> {
        let bytes = b64
            .decode(s.trim())
            .map_err(|e| Error::other(format!("bad base64: {e}")))?;
        String::from_utf8(bytes).map_err(|e| Error::other(e.to_string()))
    };
    let pk = minisign_verify::PublicKey::decode(&decode(pubkey_b64)?)
        .map_err(|e| Error::other(format!("bad public key: {e}")))?;
    let sig = minisign_verify::Signature::decode(&decode(sig_b64)?)
        .map_err(|e| Error::other(format!("bad signature: {e}")))?;
    pk.verify(data, &sig, true).map_err(|_| {
        Error::other("signature check failed: the download was not signed by the app’s release key")
    })
}

fn old_exe_path(exe: &std::path::Path) -> PathBuf {
    let mut p = exe.as_os_str().to_owned();
    p.push(".old");
    PathBuf::from(p)
}

/// Remove the previous exe left behind by a portable update.
pub fn cleanup_old_exe() {
    if let Ok(exe) = std::env::current_exe() {
        let old = old_exe_path(&exe);
        if old.exists() {
            let _ = std::fs::remove_file(old);
        }
    }
}

// Prefer the branded asset, but older releases only have the original name.
async fn portable_signature(
    client: &reqwest::Client,
    release: &str,
    version: &str,
) -> Result<(String, String)> {
    let mut base = format!("{release}/Argonaut_{version}_x64-portable.exe");
    let mut response = client.get(format!("{base}.sig")).send().await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        base = format!("{release}/StashDDL_{version}_x64-portable.exe");
        response = client.get(format!("{base}.sig")).send().await?;
    }
    Ok((base, response.error_for_status()?.text().await?))
}

async fn download_portable(app: &AppHandle<Rt>, core: &Core, version: &str) -> Result<(Vec<u8>, String)> {
    let release = format!("https://github.com/{REPO}/releases/download/v{version}");
    let client = core
        .http
        .builder()?
        .user_agent("StashDDL-updater")
        .build()?;
    let (base, sig) = portable_signature(&client, &release, version).await?;
    let resp = client.get(&base).send().await?.error_for_status()?;
    let total = resp.content_length();
    let mut bytes = Vec::with_capacity(total.unwrap_or(0) as usize);
    let mut stream = resp.bytes_stream();
    use futures_util::StreamExt;
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk?);
        let _ = app.emit(
            "update-progress",
            UpdateProgress {
                downloaded: bytes.len() as u64,
                total,
            },
        );
    }
    verify_signature(&bytes, &sig, &pubkey()?)?;
    Ok((bytes, sig))
}

fn portable_update_target(exe: &std::path::Path, version: &str) -> PathBuf {
    let branded = semver::Version::parse(version)
        .is_ok_and(|v| v >= semver::Version::new(0, 2, 470));
    if branded && exe.file_name().and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("stashddl.exe"))
    {
        let renamed = exe.with_file_name("TheArgonaut.exe");
        // Preserve any existing sibling, including a link or a directory.
        if std::fs::symlink_metadata(&renamed).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            return renamed;
        }
    }
    exe.to_owned()
}

fn replace_portable(
    exe: &std::path::Path,
    target: &std::path::Path,
    bytes: &[u8],
    launch: impl FnOnce(&std::path::Path) -> std::io::Result<()>,
) -> Result<()> {
    use std::{fs, io::Write};

    let old = old_exe_path(exe);
    let _ = fs::remove_file(&old);
    // Keep the previous exe in the same folder so a failed write or launch
    // can be rolled back. On a rename it is also a manual rollback copy.
    fs::rename(exe, &old)?;
    let mut created = false;
    let install = (|| {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(target)?;
        created = true;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        launch(target)
    })();
    if let Err(err) = install {
        if created {
            let _ = fs::remove_file(target);
        }
        let rollback = match fs::symlink_metadata(exe) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::rename(&old, exe),
            Err(e) => Err(e),
            Ok(_) => Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "the original path is occupied")),
        };
        if let Err(rollback) = rollback {
            return Err(Error::other(format!(
                "portable update failed: {err}; could not restore the previous executable from {}: {rollback}",
                old.display(),
            )));
        }
        return Err(err.into());
    }
    Ok(())
}

pub(crate) fn swap_portable(app: &AppHandle<Rt>, version: &str, bytes: &[u8]) -> Result<()> {
    let exe = std::env::current_exe()?;
    let target = portable_update_target(&exe, version);
    replace_portable(&exe, &target, bytes, |path| {
        log::info!("portable update to {version} written, relaunching {}", path.display());
        std::process::Command::new(path).spawn().map(|_| ())
    })?;
    app.exit(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn portable_asset_prefers_brand_and_falls_back_only_if_missing() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for (status, expected) in [(200, Some("Argonaut")), (404, Some("StashDDL")), (503, None)] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let release = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let count = if status == 404 { 2 } else { 1 };
                for i in 0..count {
                    let (mut sock, _) = listener.accept().await.unwrap();
                    let mut buf = Vec::new();
                    while !buf.ends_with(b"\r\n") && buf.len() < 4096 {
                        buf.push(sock.read_u8().await.unwrap());
                    }
                    let request = String::from_utf8_lossy(&buf);
                    let prefix = if i == 0 { "Argonaut" } else { "StashDDL" };
                    assert!(request.starts_with(&format!("GET /{prefix}_0.2.999_x64-portable.exe.sig ")));
                    let code = if i == 0 { status } else { 200 };
                    sock.write_all(format!("HTTP/1.1 {code} Test\r\nContent-Length: 3\r\nConnection: close\r\n\r\nsig").as_bytes()).await.unwrap();
                }
            });
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                portable_signature(&client, &release, "0.2.999"),
            ).await.unwrap();
            if let Some(prefix) = expected {
                let (base, signature) = result.unwrap();
                assert_eq!(base, format!("{release}/{prefix}_0.2.999_x64-portable.exe"));
                assert_eq!(signature, "sig");
            } else {
                assert!(result.is_err());
            }
            server.await.unwrap();
        }
    }

    #[test]
    fn portable_rename_keeps_custom_and_occupied_names() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("StashDDL.exe");
        let branded = dir.path().join("TheArgonaut.exe");
        let custom = dir.path().join("My Media.exe");
        assert_eq!(portable_update_target(&legacy, "0.2.471"), branded);
        assert_eq!(portable_update_target(&legacy, "0.2.433"), legacy);
        assert_eq!(portable_update_target(&custom, "0.2.471"), custom);
        std::fs::write(&branded, b"existing copy").unwrap();
        assert_eq!(portable_update_target(&legacy, "0.2.471"), legacy);
        std::fs::write(&legacy, b"previous build").unwrap();
        assert!(replace_portable(&legacy, &branded, b"new build", |_| unreachable!()).is_err());
        assert_eq!(std::fs::read(&branded).unwrap(), b"existing copy");
        assert_eq!(std::fs::read(&legacy).unwrap(), b"previous build");
    }

    #[test]
    fn portable_rename_launches_new_name_and_rolls_back_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("stashddl.exe");
        let branded = portable_update_target(&legacy, "0.2.471");
        std::fs::write(&legacy, b"previous build").unwrap();
        assert!(replace_portable(&legacy, &branded, b"new build", |_| {
            Err(std::io::Error::other("could not launch"))
        }).is_err());
        assert!(!branded.exists());
        assert_eq!(std::fs::read(&legacy).unwrap(), b"previous build");

        replace_portable(&legacy, &branded, b"new build", |path| {
            assert_eq!(path, branded);
            assert_eq!(std::fs::read(path)?, b"new build");
            Ok(())
        }).unwrap();
        assert!(!legacy.exists());
        assert_eq!(std::fs::read(old_exe_path(&legacy)).unwrap(), b"previous build");
        assert_eq!(portable_update_target(&branded, "0.2.472"), branded);
        replace_portable(&branded, &branded, b"next build", |path| {
            assert_eq!(path, branded);
            assert_eq!(std::fs::read(path)?, b"next build");
            Ok(())
        }).unwrap();
    }

    #[test]
    fn embedded_pubkey_parses() {
        let pk = pubkey().unwrap();
        let text = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(pk)
                .unwrap(),
        )
        .unwrap();
        assert!(minisign_verify::PublicKey::decode(&text).is_ok());
    }

    /// Set STASHDDL_SIG_TEST=<file> with <file>.sig next to it (from
    /// `tauri signer sign`) to check a real signature.
    #[test]
    fn verifies_real_signature_when_provided() {
        let Ok(file) = std::env::var("STASHDDL_SIG_TEST") else {
            return;
        };
        let data = std::fs::read(&file).unwrap();
        let sig = std::fs::read_to_string(format!("{file}.sig")).unwrap();
        verify_signature(&data, &sig, &pubkey().unwrap()).unwrap();
        let mut bad = data.clone();
        bad.push(0);
        assert!(verify_signature(&bad, &sig, &pubkey().unwrap()).is_err());
    }
}

/// Offline test: while an update waits, running downloads finish and nothing
/// new starts; releasing the hold resumes the queue.
#[cfg(test)]
mod gate_tests {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use tauri::Manager;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use crate::core::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::{MediaFile, MediaKind, Post, SiteId};

    /// Serves 1 MB slowly (64 KB every 60 ms) for any path.
    async fn slow_server() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    let len = 1 << 20;
                    let _ = sock
                        .write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n").as_bytes())
                        .await;
                    let chunk = vec![7u8; 64 * 1024];
                    for _ in 0..(len / chunk.len()) {
                        if sock.write_all(&chunk).await.is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(60)).await;
                    }
                });
            }
        });
        port
    }

    fn file(port: u16, name: &str) -> MediaFile {
        MediaFile {
            preview_only: false,
            alternates: vec![],
            url: format!("http://127.0.0.1:{port}/{name}"),
            name: name.into(),
            kind: MediaKind::Other,
            thumb_url: None,
            thumbhash: None,
            sha256: None,
            md5: None,
            uploaded: None,
            size: Some(1 << 20),
            width: None,
            height: None,
            duration_ms: None,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn update_waits_for_running_downloads_and_holds_queue() {
        let port = slow_server().await;
        let tmp = std::env::temp_dir().join(format!("stashddl-gate-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into(),
            write_metadata: false,
            max_concurrent_downloads: 1,
            ..Default::default()
        };
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            settings,
            crate::storage::Dirs::for_test(&tmp),
        ));
        app.manage(core.clone());
        crate::download::spawn_supervisor(core.clone());

        let post = Post {
            site: SiteId::Cumst,
            service: "onlyfans".into(),
            creator_id: "c1".into(),
            creator_name: None,
            id: "p1".into(),
            title: "Gate".into(),
            text: String::new(),
            html: None,
            published: 0,
            added: 0,
            edited: None,
            files: vec![file(port, "a.bin"), file(port, "b.bin")],
            tags: vec![],
            is_detail: true,
            prev_id: None,
            next_id: None,
            cover_url: None,
            unlisted_files: 0,
            links: vec![],
            passwords: Vec::new(),
            skipped: Vec::new(),
            versions: Vec::new(),
            auto_tags: None,
            embed: None,
            revisions: Vec::new(),
            preview: None,
        };
        core.enqueue_post(&post, "Tester", 0).unwrap();
        let status = |name: &str| {
            crate::download::list(&core, None, 10, 0)
                .unwrap()
                .into_iter()
                .find(|r| r.name == name)
                .unwrap()
                .status
        };
        let t = Instant::now();
        while core.active.lock().is_empty() {
            assert!(t.elapsed() < Duration::from_secs(10));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // The update waits; file a finishes, file b must not start.
        super::wait_for_idle(app.handle(), &core).await.unwrap();
        assert_eq!(status("a.bin"), "done");
        assert_eq!(status("b.bin"), "queued");
        core.dl_wake.notify_one();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(
            status("b.bin"),
            "queued",
            "queue must stay on hold while the update is pending"
        );

        // Cancelling the update releases the queue.
        core.update_gate.draining.store(false, Ordering::SeqCst);
        core.dl_wake.notify_one();
        let t = Instant::now();
        while status("b.bin") != "done" {
            assert!(t.elapsed() < Duration::from_secs(20), "b never finished");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn update_drain_rejects_new_cache_units_and_counts_finished_units() {
        let gate = super::UpdateGate::default();
        let first = gate.begin_work().unwrap();
        let second = gate.begin_work().unwrap();
        gate.draining.store(true, Ordering::SeqCst);
        assert!(gate.begin_work().is_none());
        assert_eq!(gate.active_work.load(Ordering::SeqCst), 2);
        drop(first);
        assert_eq!(gate.active_work.load(Ordering::SeqCst), 1);
        drop(second);
        assert_eq!(gate.active_work.load(Ordering::SeqCst), 0);
    }

    /// While downloads are being moved or rearranged, an update doesn't
    /// install, not even with "Install now"; it goes ahead once that's done.
    #[tokio::test(flavor = "multi_thread")]
    async fn update_waits_for_a_move_even_when_forced() {
        let tmp = std::env::temp_dir().join(format!("stashddl-gate-move-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        ));
        let held = crate::relocate::hold_queue(&core).await.unwrap();
        assert!(crate::relocate::hold_queue(&core).await.is_err());
        core.update_gate.force.store(true, Ordering::SeqCst);
        let handle = app.handle().clone();
        let core2 = core.clone();
        let wait = tokio::spawn(async move { super::wait_for_idle(&handle, &core2).await });
        tokio::time::sleep(Duration::from_millis(1600)).await;
        assert!(!wait.is_finished(), "the update didn't wait for the move");
        let start = Instant::now();
        drop(held);
        wait.await.unwrap().unwrap();
        assert!(start.elapsed() < Duration::from_secs(3));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

/// The updater uses the app's proxy setting too.
trait WithProxy: Sized {
    fn with_proxy_of(self, app: &AppHandle<Rt>) -> Result<Self>;
}

impl WithProxy for tauri_plugin_updater::UpdaterBuilder {
    fn with_proxy_of(self, app: &AppHandle<Rt>) -> Result<Self> {
        use tauri::Manager;
        let Some(core) = app.try_state::<Arc<Core>>() else {
            return Ok(self);
        };
        let p = core.http.proxy();
        Ok(match (p.mode.as_str(), crate::proxy::url(&p)?) {
            ("manual", Some(u)) => self.proxy(u),
            ("none", _) => self.no_proxy(),
            _ => self,
        })
    }
}

// ---- changelog -------------------------------------------------------------------

/// One release's notes, for the changelog in the app.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    pub version: String,
    /// Unix seconds.
    pub published: i64,
    pub notes: String,
    /// A testing build (shown on the testing channel only).
    pub prerelease: bool,
    pub installable: bool,
}

static CHANGELOG: std::sync::Mutex<Vec<((u32, bool), i64, Vec<Release>)>> = std::sync::Mutex::new(Vec::new());

/// Release notes without the commit trailers and the compare link.
fn tidy_notes(body: &str) -> String {
    let lines: Vec<&str> = body
        .lines()
        .filter(|l| {
            let t = l.trim();
            !(t.starts_with("Co-Authored-By:") || t.starts_with("Claude-Session:") || t.starts_with("**All changes:**"))
        })
        .collect();
    let mut out = lines.join("\n");
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    out.trim().to_string()
}

fn changelog_asset(assets: &serde_json::Value, portable: bool) -> bool {
    use tauri::utils::config::BundleType;
    let suffix = match kind(portable) {
        UpdateKind::Manual => return false,
        UpdateKind::Portable => "-portable.exe",
        UpdateKind::Installer if cfg!(target_os = "macos") => ".app.tar.gz",
        UpdateKind::Installer if cfg!(target_os = "linux") => ".AppImage",
        UpdateKind::Installer => match tauri::utils::platform::bundle_type() {
            Some(BundleType::Msi) => ".msi",
            _ => "-setup.exe",
        },
    };
    let names: Vec<_> = assets.as_array().into_iter().flatten()
        .filter_map(|a| a["name"].as_str()).collect();
    names.contains(&"latest.json") && names.iter().any(|n| {
        n.ends_with(suffix) && names.contains(&format!("{n}.sig").as_str())
    })
}

/// A page (1-based, 50 each) of the releases' notes, newest first, from
/// GitHub; kept for 2 minutes.
pub async fn changelog(http: &crate::http::Http, page: u32, portable: bool) -> Result<Vec<Release>> {
    let key = (page, portable);
    let now = crate::db::now();
    if let Some((_, _, r)) = CHANGELOG.lock().unwrap().iter().find(|(p, at, _)| *p == key && now - at < 120) {
        return Ok(r.clone());
    }
    let req = http.github_metadata(&format!("https://api.github.com/repos/{REPO}/releases?per_page=50&page={page}"));
    let resp = http.send(req).await?;
    let status = resp.status().as_u16();
    if status == 401 {
        return Err(Error::other("GitHub rejected the token. Replace or clear it in Settings → Accounts."));
    }
    if status == 429 || (status == 403 && (!http.has_github_token()
        || resp.headers().get("x-ratelimit-remaining").and_then(|v| v.to_str().ok()) == Some("0")
        || resp.headers().contains_key("retry-after")))
    {
        return Err(Error::other("GitHub is limiting requests for now; try again in a while"));
    }
    if status == 403 {
        return Err(Error::other("GitHub denied access. Check the token's read permissions in GitHub."));
    }
    if !(200..300).contains(&status) {
        return Err(Error::other(format!("GitHub answered {status}")));
    }
    let v: serde_json::Value = resp.json().await?;
    let out: Vec<Release> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["draft"] != true)
        .filter_map(|r| {
            let tag = r["tag_name"].as_str().filter(|t| *t != "testing")?;
            let published = r["published_at"]
                .as_str()
                .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())
                .map(|d| d.timestamp())
                .unwrap_or(0);
            Some(Release {
                version: tag.trim_start_matches('v').to_string(),
                published,
                notes: tidy_notes(r["body"].as_str().unwrap_or("")),
                prerelease: r["prerelease"] == true,
                installable: tag.starts_with('v') && changelog_asset(&r["assets"], portable),
            })
        })
        .collect();
    let mut cache = CHANGELOG.lock().unwrap();
    cache.retain(|(p, _, _)| *p != key);
    cache.push((key, now, out.clone()));
    Ok(out)
}

#[cfg(test)]
mod channel_tests {
    #[test]
    fn manual_selection_only_accepts_newer_numeric_releases() {
        let current = semver::Version::parse("0.2.356").unwrap();
        assert_eq!(super::selected_version(&current, "0.2.357").unwrap().to_string(), "0.2.357");
        let picked = super::selected_version(&current, "0.2.357").unwrap();
        let latest = semver::Version::parse("0.2.359").unwrap();
        assert!(super::matches_selected(&current, &picked, &picked));
        assert!(!super::matches_selected(&current, &latest, &picked));
        for rejected in ["0.2.356", "0.2.355", "../../testing", "0.2.357-beta", "0.2.357+other"] {
            assert!(super::selected_version(&current, rejected).is_err());
        }
    }

    #[test]
    fn what_each_channel_offers() {
        let v = |s: &str| semver::Version::parse(s).unwrap();
        // Newer is always offered.
        assert!(super::offered(&v("0.2.500"), &v("0.2.505"), true, false));
        assert!(super::offered(&v("0.2.500"), &v("0.2.505"), false, false));
        // Older only on the way back from a testing build to stable.
        assert!(!super::offered(&v("0.2.505"), &v("0.2.500"), true, true));
        assert!(!super::offered(&v("0.2.505"), &v("0.2.500"), false, false));
        assert!(super::offered(&v("0.2.505"), &v("0.2.500"), false, true));
        assert!(!super::offered(&v("0.2.500"), &v("0.2.500"), false, true));
    }
}

#[cfg(test)]
mod changelog_tests {
    #[test]
    fn notes_lose_trailers() {
        let body = "Title line\n\nBody text.\n\nCo-Authored-By: X <x@y>\n\n\n**All changes:** https://x/compare/a...b\n";
        assert_eq!(super::tidy_notes(body), "Title line\n\nBody text.");
    }
}
