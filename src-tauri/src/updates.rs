//! Self-update.
//!
//! * Installed builds (NSIS/MSI on Windows, .app on macOS, AppImage on
//!   Linux) use Tauri's signed updater, which reads `latest.json` from the
//!   newest GitHub release.
//! * The portable Windows build replaces its own exe: it downloads
//!   `StashDDL_<v>_x64-portable.exe` from the same release, verifies the
//!   minisign signature against the public key embedded in the app, renames
//!   the running exe to `.old`, writes the new one in its place and relaunches.
//! * .deb/.rpm installs are owned by the system package manager, so they only
//!   get a link to the release page.

use std::path::PathBuf;

use base64::Engine;
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tauri_plugin_updater::UpdaterExt;

use crate::core::Rt;
use crate::error::{Error, Result};

pub const REPO: &str = "CuddleBear92/StashDDL";

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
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
    pub available: bool,
    pub version: Option<String>,
    pub notes: Option<String>,
    pub date: Option<String>,
    pub kind: UpdateKind,
    pub release_url: String,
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

pub fn release_url(version: &str) -> String {
    format!("https://github.com/{REPO}/releases/tag/v{version}")
}

fn check_error(e: tauri_plugin_updater::Error) -> Error {
    let msg = e.to_string();
    if msg.contains("valid release JSON") {
        Error::other("No update information is published yet (the newest release has no latest.json).")
    } else {
        Error::other(format!("Update check failed: {msg}"))
    }
}

pub async fn check(app: &AppHandle<Rt>, portable: bool) -> Result<UpdateInfo> {
    let current = app.package_info().version.to_string();
    let update = app
        .updater()
        .map_err(|e| Error::other(e.to_string()))?
        .check()
        .await
        .map_err(check_error)?;
    let kind = kind(portable);
    Ok(match update {
        Some(u) => UpdateInfo {
            current_version: current,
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
            available: false,
            version: None,
            notes: None,
            date: None,
            kind,
        },
    })
}

/// Download and install the available update, then restart.
pub async fn install(app: &AppHandle<Rt>, portable: bool) -> Result<()> {
    let update = app
        .updater()
        .map_err(|e| Error::other(e.to_string()))?
        .check()
        .await
        .map_err(check_error)?
        .ok_or_else(|| Error::other("already up to date"))?;
    match kind(portable) {
        UpdateKind::Installer => {
            let mut downloaded = 0u64;
            let app2 = app.clone();
            update
                .download_and_install(
                    move |chunk, total| {
                        downloaded += chunk as u64;
                        let _ = app2.emit("update-progress", UpdateProgress { downloaded, total });
                    },
                    || {},
                )
                .await
                .map_err(|e| Error::other(format!("update failed: {e}")))?;
            app.restart();
        }
        UpdateKind::Portable => install_portable(app, &update.version).await,
        UpdateKind::Manual => Err(Error::other("this build can't update itself; download the new version from the release page")),
    }
}

fn pubkey() -> Result<String> {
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
        let bytes = b64.decode(s.trim()).map_err(|e| Error::other(format!("bad base64: {e}")))?;
        String::from_utf8(bytes).map_err(|e| Error::other(e.to_string()))
    };
    let pk = minisign_verify::PublicKey::decode(&decode(pubkey_b64)?)
        .map_err(|e| Error::other(format!("bad public key: {e}")))?;
    let sig = minisign_verify::Signature::decode(&decode(sig_b64)?)
        .map_err(|e| Error::other(format!("bad signature: {e}")))?;
    pk.verify(data, &sig, true).map_err(|_| Error::other("signature check failed: the download was not signed by StashDDL"))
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

async fn install_portable(app: &AppHandle<Rt>, version: &str) -> Result<()> {
    let base = format!("https://github.com/{REPO}/releases/download/v{version}/StashDDL_{version}_x64-portable.exe");
    let client = reqwest::Client::builder().user_agent("StashDDL-updater").build()?;
    let sig = client.get(format!("{base}.sig")).send().await?.error_for_status()?.text().await?;
    let resp = client.get(&base).send().await?.error_for_status()?;
    let total = resp.content_length();
    let mut bytes = Vec::with_capacity(total.unwrap_or(0) as usize);
    let mut stream = resp.bytes_stream();
    use futures_util::StreamExt;
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk?);
        let _ = app.emit("update-progress", UpdateProgress { downloaded: bytes.len() as u64, total });
    }
    verify_signature(&bytes, &sig, &pubkey()?)?;

    let exe = std::env::current_exe()?;
    let old = old_exe_path(&exe);
    let _ = std::fs::remove_file(&old);
    // A running exe can be renamed (not overwritten) on Windows.
    std::fs::rename(&exe, &old)?;
    if let Err(e) = std::fs::write(&exe, &bytes) {
        let _ = std::fs::rename(&old, &exe);
        return Err(e.into());
    }
    log::info!("portable update to {version} written, relaunching");
    std::process::Command::new(&exe).spawn()?;
    app.exit(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_pubkey_parses() {
        let pk = pubkey().unwrap();
        let text = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(pk).unwrap()).unwrap();
        assert!(minisign_verify::PublicKey::decode(&text).is_ok());
    }

    /// Set STASHDDL_SIG_TEST=<file> with <file>.sig next to it (from
    /// `tauri signer sign`) to check a real signature.
    #[test]
    fn verifies_real_signature_when_provided() {
        let Ok(file) = std::env::var("STASHDDL_SIG_TEST") else { return };
        let data = std::fs::read(&file).unwrap();
        let sig = std::fs::read_to_string(format!("{file}.sig")).unwrap();
        verify_signature(&data, &sig, &pubkey().unwrap()).unwrap();
        let mut bad = data.clone();
        bad.push(0);
        assert!(verify_signature(&bad, &sig, &pubkey().unwrap()).is_err());
    }
}
