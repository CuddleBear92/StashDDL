//! Explicit removal of old SQLite copies, not a change to the active accounts.
use std::collections::BTreeMap;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use serde_json::Value;

use crate::{db::Db, error::Result};

#[derive(Serialize)]
pub(crate) struct Cleanup {
    pub copies: BTreeMap<String, usize>,
    pub removed: usize,
    pub kept: usize,
}

struct Scan<'a> {
    conn: &'a Connection,
    selection: Option<Option<&'a str>>, // preview / all / one provider
    result: Cleanup,
}

impl Scan<'_> {
    fn record(&mut self, id: &str, vault: Option<(&str, &str)>) -> bool {
        if !self
            .selection
            .is_some_and(|only| only.is_none_or(|only| only == id))
        {
            *self.result.copies.entry(id.into()).or_default() += 1;
            return false;
        }
        // Inactive recovery/detached records have no runtime reader. For the
        // others require a prior migration or explicit Forget and a readable vault.
        if vault.is_some_and(|(scope, target)| {
            !crate::credential_vault::legacy_cleanup_allowed(self.conn, scope, target)
                .unwrap_or(false)
        }) {
            *self.result.copies.entry(id.into()).or_default() += 1;
            self.result.kept += 1;
            return false;
        }
        self.result.removed += 1;
        true
    }

    fn logins(&mut self) -> Result<()> {
        let mut stmt = self.conn.prepare(
            "SELECT kind, target, username FROM saved_logins
             WHERE kind IN ('site', 'booru', 'host') AND password <> ''",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        for (kind, target, user) in rows {
            let scope = crate::logins::vault_scope(&kind)?;
            let identity = crate::logins::vault_target(&target, &user);
            if !self.record(&format!("{kind}:{target}"), Some((scope, &identity))) {
                continue;
            }
            // Keep the account mapping if the SQLite row was its only source.
            let mapping = if kind == "site" {
                "INSERT OR IGNORE INTO credential_site_accounts(site, username, failed_at, error)
                 SELECT target, username, failed_at, error FROM saved_logins"
            } else {
                "INSERT OR IGNORE INTO credential_logins(kind, target, username, failed_at, error)
                 SELECT kind, target, username, failed_at, error FROM saved_logins"
            };
            let filter = " WHERE kind = ?1 AND target = ?2 AND username = ?3";
            self.conn
                .execute(&format!("{mapping}{filter}"), params![kind, target, user])?;
            self.conn.execute(
                &format!("DELETE FROM saved_logins{filter}"),
                params![kind, target, user],
            )?;
        }
        for host in ["gofile", "pixeldrain"] {
            let has_key: bool = self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM host_accounts WHERE host = ?1 AND session <> '')",
                [host],
                |row| row.get(0),
            )?;
            if has_key && self.record(&format!("host:{host}"), Some(("file-host-key", host))) {
                self.conn.execute(
                    "UPDATE host_accounts SET session = '' WHERE host = ?1",
                    [host],
                )?;
            }
        }
        Ok(())
    }

    fn proxy(&mut self, json: &mut Value, active: bool) -> bool {
        let Ok(mut proxy) = serde_json::from_value::<crate::settings::ProxySettings>(json.clone())
        else {
            return false;
        };
        if proxy.password.is_empty() && !proxy.host.contains('@') {
            return false;
        }
        proxy.split_legacy_address();
        let identity = proxy.vault_target();
        if !self.record("proxy", active.then_some(("proxy-password", &identity))) {
            return false;
        }
        if let Some(fields) = json.as_object_mut() {
            fields.remove("password");
            fields.insert("host".into(), proxy.host.into());
            fields.insert("username".into(), proxy.username.into());
            if active {
                fields.insert("passwordSaved".into(), true.into());
            }
        }
        true
    }

    fn settings(&mut self, key: &str, active: bool) -> Result<()> {
        let Some(mut app) = read_json(self.conn, key)? else {
            return Ok(());
        };
        let mut edited = app.get_mut("proxy").is_some_and(|p| self.proxy(p, active));
        if let Some(clients) = app
            .pointer_mut("/hydrus/clients")
            .and_then(Value::as_array_mut)
        {
            for (i, client) in clients.iter_mut().enumerate() {
                if !nonempty(&client["accessKey"]) {
                    continue;
                }
                let id = client["id"]
                    .as_str()
                    .filter(|id| !id.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("legacy-hydrus-{i}"));
                let url = crate::hydrus::normalize_url(client["url"].as_str().unwrap_or_default());
                let identity = serde_json::json!([id, url]).to_string();
                if self.record("hydrus", active.then_some(("hydrus-key", &identity))) {
                    if let Some(fields) = client.as_object_mut() {
                        fields.remove("accessKey");
                    }
                    edited = true;
                }
            }
        }
        if let Some(boards) = app
            .pointer_mut("/boorus/sites")
            .and_then(Value::as_object_mut)
        {
            for (board, account) in boards {
                if nonempty(&account["apiKey"])
                    && self.record(
                        &format!("booru:{board}"),
                        active.then_some(("booru-key", board.as_str())),
                    )
                {
                    if let Some(fields) = account.as_object_mut() {
                        fields.remove("apiKey");
                    }
                    edited = true;
                }
            }
        }
        if edited {
            self.save_json(key, &app)?;
        }
        Ok(())
    }

    fn save_json(&self, key: &str, value: &Value) -> Result<()> {
        self.conn.execute(
            "UPDATE settings SET value = ?2 WHERE key = ?1",
            params![key, serde_json::to_string(value)?],
        )?;
        Ok(())
    }

    fn detached(&mut self) -> Result<()> {
        let key = "credential_vault.proxy_legacy";
        if let Some(mut proxy) = read_json(self.conn, key)? {
            if self.proxy(&mut proxy, true) {
                self.conn
                    .execute("DELETE FROM settings WHERE key = ?1", [key])?;
            }
        }
        let key = "credential_vault.hydrus_legacy";
        if let Some(Value::Array(mut clients)) = read_json(self.conn, key)? {
            let before = clients.len();
            clients.retain(|c| !(nonempty(&c["accessKey"]) && self.record("hydrus", None)));
            if clients.len() != before {
                self.save_json(key, &Value::Array(clients))?;
            }
        }
        let mut stmt = self.conn.prepare(
            "SELECT key, value FROM settings WHERE key GLOB 'credential_vault.booru_legacy.*'",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        for (key, raw) in rows {
            if let Ok((board, _, secret)) = serde_json::from_str::<(String, String, String)>(&raw) {
                if !secret.is_empty() && self.record(&format!("booru:{board}"), None) {
                    self.conn
                        .execute("DELETE FROM settings WHERE key = ?1", [key])?;
                }
            }
        }
        Ok(())
    }
}

fn nonempty(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.is_empty())
}

fn read_json(conn: &Connection, key: &str) -> Result<Option<Value>> {
    let raw: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(raw.and_then(|raw| serde_json::from_str(&raw).ok()))
}

pub(crate) fn run(db: &Db, selection: Option<Option<&str>>) -> Result<Cleanup> {
    let _settings = crate::settings::LEGACY_SETTINGS_WRITE.lock().unwrap();
    let mut conn = db.conn()?;
    let previous: Option<i64> = if selection.is_some() {
        let prior = conn.pragma_query_value(None, "secure_delete", |r| r.get(0))?;
        conn.pragma_update(None, "secure_delete", true)?;
        Some(prior)
    } else {
        None
    };
    let result = scan_on_connection(&mut conn, selection);
    if let Some(prior) = previous {
        if conn.pragma_update(None, "secure_delete", prior).is_err() {
            log::warn!("Could not restore SQLite secure_delete setting after credential cleanup");
        }
    }
    result
}

fn scan_on_connection(conn: &mut Connection, selection: Option<Option<&str>>) -> Result<Cleanup> {
    let tx = conn.transaction_with_behavior(if selection.is_some() {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    })?;
    let mut scan = Scan {
        conn: &tx,
        selection,
        result: Cleanup {
            copies: BTreeMap::new(),
            removed: 0,
            kept: 0,
        },
    };
    scan.logins()?;
    scan.settings("app", true)?;
    scan.settings("app.settings_recovery", false)?;
    scan.detached()?;
    let result = scan.result;
    tx.commit()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credential_vault as vault;

    #[test]
    fn scoped_then_bulk_cleanup_preserves_vault_sessions_and_unmigrated_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.db");
        let db = Db::open(&path).unwrap();
        let conn = db.conn().unwrap();
        conn.execute_batch(
            "INSERT INTO saved_logins VALUES
               ('booru','paheal','tester','old-paheal',0,NULL,NULL),
               ('booru','idolcomplex','tester','forgotten-idol',0,NULL,NULL),
               ('booru','sankaku','tester','not-migrated',0,NULL,NULL),
               ('site','pawchive','tester','old-mirror',0,NULL,NULL);
             INSERT INTO host_accounts VALUES ('gofile','', 'legacy-key',0), ('mega','tester','live-session',0);
             INSERT INTO accounts VALUES ('pawchive','tester','live-cookie',0);",
        ).unwrap();
        drop(conn);
        db.set_setting("app", r#"{"boorus":{"sites":{"paheal":{"user":"tester","apiKey":"legacy-session"}}},"hydrus":{"clients":[{"id":"h0","url":"http://127.0.0.1:45869","accessKey":"old-hydrus","name":"Keep"}]},"extra":"keep me"}"#).unwrap();
        db.set_setting(
            "app.settings_recovery",
            r#"{"boorus":{"sites":{"paheal":{"apiKey":"older-session"}}},"extra":"keep recovery"}"#,
        )
        .unwrap();
        db.set_setting(
            "credential_vault.booru_legacy.paheal",
            r#"["paheal","prior","detached-copy"]"#,
        )
        .unwrap();
        let target = crate::logins::vault_target("paheal", "tester");
        let idol = crate::logins::vault_target("idolcomplex", "tester");
        let mirror = crate::logins::vault_target("pawchive", "tester");
        let hud = serde_json::json!(["h0", crate::hydrus::normalize_url("http://127.0.0.1:45869")])
            .to_string();
        vault::set(&db, "booru-password", &target, Some("current-paheal")).unwrap();
        vault::set(&db, "booru-password", &idol, None).unwrap();
        vault::set(&db, "mirror-password", &mirror, Some("current-mirror")).unwrap();
        vault::set(&db, "booru-key", "paheal", Some("current-booru-session")).unwrap();
        vault::set(&db, "file-host-key", "gofile", Some("current-key")).unwrap();
        vault::set(&db, "hydrus-key", &hud, Some("current-hydrus")).unwrap();
        let count = run(&db, None).unwrap();
        assert_eq!(count.copies["booru:paheal"], 4);
        assert_eq!(count.copies.values().sum::<usize>(), 9);
        assert_eq!(count.removed, 0);

        let scoped = run(&db, Some(Some("booru:paheal"))).unwrap();
        assert_eq!(scoped.removed, 4);
        assert!(!scoped.copies.contains_key("booru:paheal"));
        assert_eq!(scoped.copies["booru:idolcomplex"], 1);
        assert_eq!(scoped.copies["host:gofile"], 1);
        let bulk = run(&db, Some(None)).unwrap();
        assert_eq!((bulk.removed, bulk.kept), (4, 1));
        assert_eq!(bulk.copies, BTreeMap::from([("booru:sankaku".into(), 1)]));

        let restarted = Db::open(&path).unwrap();
        let load = |scope, name| vault::get(&restarted, scope, name, None).unwrap();
        assert_eq!(
            load("booru-password", &target).as_deref(),
            Some("current-paheal")
        );
        assert_eq!(load("booru-password", &idol), None);
        assert_eq!(
            load("mirror-password", &mirror).as_deref(),
            Some("current-mirror")
        );
        assert_eq!(
            load("file-host-key", "gofile").as_deref(),
            Some("current-key")
        );
        assert_eq!(load("hydrus-key", &hud).as_deref(), Some("current-hydrus"));
        let conn = restarted.conn().unwrap();
        let scalar = |sql| conn.query_row(sql, [], |r| r.get::<_, String>(0)).unwrap();
        assert_eq!(scalar("SELECT password FROM saved_logins"), "not-migrated");
        assert_eq!(
            scalar("SELECT username FROM credential_site_accounts WHERE site='pawchive'"),
            "tester"
        );
        assert_eq!(
            scalar("SELECT cookies FROM accounts WHERE site='pawchive'"),
            "live-cookie"
        );
        assert_eq!(
            scalar("SELECT session FROM host_accounts WHERE host='mega'"),
            "live-session"
        );
        assert_eq!(
            scalar("SELECT session FROM host_accounts WHERE host='gofile'"),
            ""
        );
        let settings = read_json(&conn, "app").unwrap().unwrap();
        assert_eq!(settings["extra"], "keep me");
        assert_eq!(settings["hydrus"]["clients"][0]["name"], "Keep");
        assert!(settings.pointer("/hydrus/clients/0/accessKey").is_none());
        assert!(settings.pointer("/boorus/sites/paheal/apiKey").is_none());
        assert_eq!(
            read_json(&conn, "app.settings_recovery").unwrap().unwrap()["extra"],
            "keep recovery"
        );
        assert_eq!(run(&restarted, Some(None)).unwrap().removed, 0);
    }
}
