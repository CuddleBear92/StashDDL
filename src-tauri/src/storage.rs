//! Where StashDDL keeps its database and caches.
//!
//! * **Installed** (default): the OS app-data and cache folders.
//! * **Portable**: a `portable` file next to the executable switches
//!   everything into a data folder beside it, so the app and its library
//!   can live on a USB stick or in a synced folder. A relative download folder
//!   (default `Downloads`) is resolved against the executable's folder, so it
//!   survives drive-letter changes.
//!
//! "Next to the executable" means the folder holding the `.exe` on Windows,
//! the folder holding the `.AppImage` on Linux, and the folder holding the
//! `.app` bundle on macOS.

use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::Manager;

use crate::core::Rt;
use crate::error::{Error, Result};

pub const MARKER: &str = "portable";
#[cfg(windows)]
pub(crate) use crate::storage_migration::DB_FILE;
#[cfg(not(windows))]
pub const DATA_DIR: &str = "StashDDL-data";
#[cfg(not(windows))]
pub const DB_FILE: &str = "stashddl.db";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Dirs {
    pub portable: bool,
    /// Folder the app runs from (see module docs).
    pub app_dir: PathBuf,
    pub data: PathBuf,
    pub thumbs: PathBuf,
    /// Base for relative download folders.
    pub downloads_base: PathBuf,
    /// The installed-mode data folder (used when switching modes).
    pub system_data: PathBuf,
    pub system_cache: PathBuf,
}

impl Dirs {
    pub fn db_path(&self) -> PathBuf {
        self.data.join(DB_FILE)
    }

    #[cfg(test)]
    pub fn for_test(root: &Path) -> Self {
        Dirs {
            portable: false,
            app_dir: root.to_path_buf(),
            data: root.to_path_buf(),
            thumbs: root.join("thumbs"),
            downloads_base: root.to_path_buf(),
            system_data: root.to_path_buf(),
            system_cache: root.to_path_buf(),
        }
    }
}

/// The folder the user sees the app in.
pub fn app_dir() -> Option<PathBuf> {
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        return PathBuf::from(appimage).parent().map(Path::to_path_buf);
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.to_path_buf();
    // macOS: .../StashDDL.app/Contents/MacOS/stashddl -> folder holding the .app
    if cfg!(target_os = "macos") {
        if let Some(app) = dir
            .ancestors()
            .find(|p| p.extension().is_some_and(|e| e == "app"))
        {
            return app.parent().map(Path::to_path_buf);
        }
    }
    Some(dir)
}

pub fn resolve(app: &tauri::App<Rt>) -> Result<Dirs> {
    let system_data = app
        .path()
        .app_data_dir()
        .map_err(|e| Error::other(e.to_string()))?;
    let system_cache = app
        .path()
        .app_cache_dir()
        .map_err(|e| Error::other(e.to_string()))?;
    let app_dir = app_dir().unwrap_or_else(|| system_data.clone());
    let portable = app_dir.join(MARKER).is_file();
    #[cfg(windows)]
    let data = crate::storage_migration::prepare(&app_dir, &system_data, portable)?;
    #[cfg(not(windows))]
    let data = if portable { app_dir.join(DATA_DIR) } else { system_data.clone() };
    let cache = if portable { data.join("cache") } else { system_cache.clone() };
    std::fs::create_dir_all(&data)?;
    let thumbs = cache.join("thumbs");
    std::fs::create_dir_all(&thumbs)?;
    let downloads_base = if portable {
        app_dir.clone()
    } else {
        app.path()
            .download_dir()
            .unwrap_or_else(|_| system_data.clone())
    };
    Ok(Dirs {
        portable,
        app_dir,
        data,
        thumbs,
        downloads_base,
        system_data,
        system_cache,
    })
}

/// Default download folder: `Downloads` beside the app when portable,
/// otherwise `<OS Downloads>/StashDDL`.
pub fn default_download_root(d: &Dirs) -> String {
    if d.portable {
        "Downloads".into()
    } else {
        d.downloads_base
            .join("StashDDL")
            .to_string_lossy()
            .into_owned()
    }
}

/// Absolute download folder for a (possibly relative) setting.
pub fn absolute_root(d: &Dirs, root: &str) -> PathBuf {
    let p = PathBuf::from(root);
    if p.is_absolute() {
        p
    } else {
        d.downloads_base.join(p)
    }
}

/// In portable mode, store folders inside the app folder as relative paths.
pub fn portable_relative(d: &Dirs, root: &str) -> String {
    if !d.portable {
        return root.to_string();
    }
    match Path::new(root).strip_prefix(&d.app_dir) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
        _ => root.to_string(),
    }
}

/// Copy the live database to the other mode's location and flip the marker.
/// The app must restart afterwards. An existing database at the destination
/// is kept as a timestamped backup, never overwritten.
pub fn switch_mode(d: &Dirs, db: &crate::db::Db, to_portable: bool) -> Result<PathBuf> {
    if to_portable == d.portable {
        return Err(Error::other("already in that mode"));
    }
    #[cfg(windows)]
    let target_dir = crate::storage_migration::prepare(&d.app_dir, &d.system_data, to_portable)?;
    #[cfg(not(windows))]
    let target_dir = if to_portable {
        d.app_dir.join(DATA_DIR)
    } else {
        d.system_data.clone()
    };
    std::fs::create_dir_all(&target_dir)
        .map_err(|e| Error::other(format!("can't write to {}: {e}", target_dir.display())))?;
    let target = target_dir.join(DB_FILE);
    if target.try_exists()? {
        #[cfg(windows)]
        crate::storage_migration::settle_switch_target(&target_dir)?;
        let backup = target_dir.join(format!(
            "argonaut.backup-{}.db",
            chrono::Utc::now().format("%Y%m%d-%H%M%S")
        ));
        std::fs::rename(&target, &backup)?;
        #[cfg(not(windows))]
        for ext in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(target_dir.join(format!("{DB_FILE}{ext}")));
        }
    }
    // VACUUM INTO writes a consistent single-file copy while the DB is in use.
    db.conn()?
        .execute("VACUUM INTO ?1", [target.to_string_lossy()])?;
    let marker = d.app_dir.join(MARKER);
    if to_portable {
        std::fs::write(
            &marker,
            "Delete this file to make The Argonaut use the system app-data folder again.\n",
        )
        .map_err(|e| Error::other(format!("can't write {}: {e}", marker.display())))?;
    } else {
        std::fs::remove_file(&marker)?;
    }
    Ok(target_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_roots() {
        let mut d = Dirs::for_test(Path::new("/stick/StashDDL"));
        d.portable = true;
        d.downloads_base = d.app_dir.clone();
        assert_eq!(
            absolute_root(&d, "Downloads"),
            PathBuf::from("/stick/StashDDL/Downloads")
        );
        assert_eq!(absolute_root(&d, "/media/x"), PathBuf::from("/media/x"));
        assert_eq!(portable_relative(&d, "/stick/StashDDL/Library"), "Library");
        assert_eq!(portable_relative(&d, "/elsewhere"), "/elsewhere");
    }
}
