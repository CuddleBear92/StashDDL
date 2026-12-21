//! Application credentials live in the OS vault. SQLite records migration
//! decisions and a non-secret library ID, not new credentials.
use std::sync::{Arc, Mutex};

use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};

use crate::db::Db;
use crate::error::{Error, Result};

const SERVICE: &str = "The Argonaut";
const PROFILE: &str = "credential_vault.profile";
static CHANGE: Mutex<()> = Mutex::new(());

fn unavailable() -> Error {
    Error::other("The system credential store is unavailable or locked. No credential was saved to the database.")
}

fn profile(db: &Db) -> Result<String> {
    let conn = db.conn()?;
    if let Some(id) = conn.query_row("SELECT value FROM settings WHERE key = ?1", [PROFILE], |r| r.get(0)).optional()? {
        return Ok(id);
    }
    conn.execute("INSERT OR IGNORE INTO settings (key, value) VALUES (?1, lower(hex(randomblob(16))))", [PROFILE])?;
    Ok(conn.query_row("SELECT value FROM settings WHERE key = ?1", [PROFILE], |r| r.get(0))?)
}

#[cfg(not(test))]
fn entry(account: &str) -> Result<Arc<keyring::Entry>> {
    #[cfg(windows)]
    if account.starts_with(SERVICE) {
        return keyring::Entry::new_with_target(account, SERVICE, SERVICE)
            .map(Arc::new)
            .map_err(|_| unavailable());
    }
    keyring::Entry::new(SERVICE, account).map(Arc::new).map_err(|_| unavailable())
}

#[cfg(test)]
fn entry(account: &str) -> Result<Arc<keyring::Entry>> {
    use std::{collections::HashMap, sync::LazyLock};
    static ENTRIES: LazyLock<Mutex<HashMap<String, Arc<keyring::Entry>>>> = LazyLock::new(Default::default);
    Ok(ENTRIES.lock().unwrap().entry(account.into()).or_insert_with(|| {
        Arc::new(keyring::Entry::new_with_credential(Box::new(keyring::mock::MockCredential::default())))
    }).clone())
}

/// The label uses a provider ID, never a username, URL, or secret. The suffix
/// keeps accounts and separate portable profiles isolated.
fn friendly_name(legacy_id: &str, scope: &str, target: &str) -> String {
    let login_site = if scope.ends_with("-password") {
        serde_json::from_str::<[String; 2]>(target).ok().map(|[site, _]| site)
    } else {
        None
    };
    let label = match scope {
        "hydrus-key" => "Hydrus",
        "argonaut-cache-write" => "Argonaut-Cache",
        "proxy-password" => "Proxy",
        "mirror-password" | "file-host-password" | "booru-password" => {
            login_site.as_deref().unwrap_or("Account")
        }
        "file-host-key" | "booru-key" => target,
        _ => "Account",
    };
    let label = if !label.is_empty() && label.len() <= 48 &&
        label.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        label
    } else {
        "Account"
    };
    let label = match label {
        "pawchive" => "Pawchive",
        "kemono" => "Kemono",
        "coomer" => "Coomer",
        "cumst" => "Cum.st",
        "danbooru" => "Danbooru",
        "gelbooru" => "Gelbooru",
        "gofile" => "Gofile",
        "pixeldrain" => "Pixeldrain",
        "mega" => "MEGA",
        label => label,
    };
    let id = Sha256::digest(legacy_id.as_bytes());
    format!("{SERVICE} - {label} [{}]", hex::encode(&id[..16]))
}

fn location(db: &Db, scope: &str, target: &str) -> Result<(String, String, String)> {
    Ok(location_for_profile(&profile(db)?, scope, target))
}

fn location_for_profile(profile: &str, scope: &str, target: &str) -> (String, String, String) {
    let old = format!("{profile}:{}:{}", hex::encode(scope), hex::encode(target));
    (friendly_name(&old, scope, target), format!("credential_vault.handled:{old}"), old)
}

fn delete(entry: &keyring::Entry) -> Result<()> {
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err(unavailable()),
    }
}

fn read(entry: &keyring::Entry) -> Result<Option<String>> {
    match entry.get_secret() {
        Ok(secret) => String::from_utf8(secret).map(Some).map_err(|_| unavailable()),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err(unavailable()),
    }
}

fn write_verified(entry: &keyring::Entry, value: &str) -> Result<()> {
    entry.set_secret(value.as_bytes()).map_err(|_| unavailable())?;
    if read(entry)?.as_deref() != Some(value) {
        return Err(Error::other("Could not verify the credential in the system credential store."));
    }
    Ok(())
}

/// Read-only gate for removing an old database copy. A handled identity
/// with no entry is already forgotten; failure to open the vault is not.
pub(crate) fn legacy_cleanup_allowed(conn: &rusqlite::Connection, scope: &str, target: &str) -> Result<bool> {
    let profile: Option<String> = conn.query_row(
        "SELECT value FROM settings WHERE key = ?1", [PROFILE], |r| r.get(0),
    ).optional()?;
    let Some(profile) = profile else { return Ok(false) };
    let (name, marker, old) = location_for_profile(&profile, scope, target);
    let handled: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM settings WHERE key = ?1)",
        [marker], |r| r.get(0),
    )?;
    if !handled { return Ok(false); }
    if read(&*entry(&name)?)?.is_none() {
        read(&*entry(&old)?)?;
    }
    Ok(true)
}

/// Copies an existing secret only if no newer value or clear decision exists.
/// The legacy value is never returned or used without a successful vault read.
pub(crate) fn get(db: &Db, scope: &str, target: &str, legacy: Option<&str>) -> Result<Option<String>> {
    let _guard = CHANGE.lock().unwrap();
    let (name, marker, old) = location(db, scope, target)?;
    let handled = db.get_setting(&marker)?.is_some();
    let legacy = legacy.filter(|value| !value.is_empty());
    if !handled && legacy.is_none() {
        return Ok(None);
    }
    let current = entry(&name)?;
    if let Some(value) = read(&current)? {
        if !handled {
            db.set_setting(&marker, "1")?;
        }
        return Ok(Some(value));
    }
    if handled {
        // The artifact-only preview used an opaque target. Move it only
        // after the new entry has been written and verified.
        let old = entry(&old)?;
        if let Some(value) = read(&old)? {
            write_verified(&current, &value)?;
            if delete(&old).is_err() {
                log::warn!("Could not remove an old Argonaut preview credential entry");
            }
            return Ok(Some(value));
        }
        return Ok(None);
    }
    let Some(legacy) = legacy else { return Ok(None) };
    write_verified(&current, legacy)?;
    db.set_setting(&marker, "1")?;
    read(&current)
}

pub(crate) fn set(db: &Db, scope: &str, target: &str, value: Option<&str>) -> Result<()> {
    let _guard = CHANGE.lock().unwrap();
    let (name, marker, old) = location(db, scope, target)?;
    let current = entry(&name)?;
    match value {
        Some(value) => {
            write_verified(&current, value)?;
            if db.get_setting(&marker)?.is_some() {
                delete(&*entry(&old)?)?;
            }
            db.set_setting(&marker, "1")?;
        }
        None => {
            // Mark first so a crash cannot re-import the SQLite row.
            // Remove the preview alias before the current entry, so a
            // failed removal cannot accidentally bring the old value back.
            db.set_setting(&marker, "1")?;
            delete(&*entry(&old)?)?;
            delete(&current)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relocates_preview_entry_and_never_reimports_after_clear() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("preview.db")).unwrap();
        let target = r#"["pawchive","private-fixture-account"]"#;
        let scope = "mirror-password";
        let (name, marker, old) = location(&db, scope, target).unwrap();
        assert!(name.starts_with("The Argonaut - Pawchive ["));
        assert!(!name.contains("private-fixture-account"));
        assert_ne!(name, location(&db, scope, r#"["pawchive","other"]"#).unwrap().0);
        entry(&old).unwrap().set_secret(b"preview-only").unwrap();
        db.set_setting(&marker, "1").unwrap();

        assert_eq!(get(&db, scope, target, Some("old-db-value")).unwrap().as_deref(), Some("preview-only"));
        assert_eq!(read(&entry(&old).unwrap()).unwrap(), None);
        assert_eq!(read(&entry(&name).unwrap()).unwrap().as_deref(), Some("preview-only"));
        set(&db, scope, target, None).unwrap();
        assert_eq!(get(&db, scope, target, Some("old-db-value")).unwrap(), None);
    }

    #[test]
    fn migration_survives_reopen_and_clear_does_not_reimport_an_untouched_old_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("migration.db");
        let db = Db::open(&path).unwrap();
        assert_eq!(get(&db, "board", "a", Some("old")).unwrap().as_deref(), Some("old"));
        set(&db, "board", "a", Some("new")).unwrap();
        let restarted = Db::open(&path).unwrap();
        assert_eq!(get(&restarted, "board", "a", Some("old")).unwrap().as_deref(), Some("new"));
        assert_eq!(get(&restarted, "other", "a", None).unwrap(), None);
        assert_eq!(get(&Db::open(&dir.path().join("clean.db")).unwrap(), "board", "a", None).unwrap(), None);
        set(&restarted, "board", "a", None).unwrap();
        assert_eq!(get(&restarted, "board", "a", Some("old")).unwrap(), None);
    }
}
