//! The network proxy setting, applied to every HTTP client the app builds.

use reqwest::{ClientBuilder, Proxy};

use crate::db::Db;
use crate::error::{Error, Result};
use crate::settings::ProxySettings;

const VAULT_SCOPE: &str = "proxy-password";
const LEGACY_KEY: &str = "credential_vault.proxy_legacy";

fn address(p: &ProxySettings) -> Result<url::Url> {
    let host = p.host.trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .trim_start_matches("socks5h://")
        .trim_start_matches("socks5://")
        .trim_end_matches('/');
    url::Url::parse(&format!("{}://{host}:{}", p.scheme, p.port))
        .map_err(|e| Error::other(format!("proxy address: {e}")))
}

fn decoded(input: &str) -> String {
    percent_encoding::percent_decode_str(input).decode_utf8_lossy().into_owned()
}

impl ProxySettings {
    /// Older builds also allowed a proxy login in the host field. Split it
    /// before displaying the settings, and move its password to the vault.
    pub(crate) fn split_legacy_address(&mut self) {
        if !self.host.contains('@') { return; }
        let Ok(url) = address(self) else {
            self.host.clear();
            return;
        };
        if self.username.is_empty() {
            self.username = decoded(url.username());
            self.password = url.password().map(decoded).unwrap_or_default();
        }
        self.host = url.host_str().unwrap_or_default().to_string();
    }

    pub(crate) fn vault_target(&self) -> String {
        serde_json::json!([self.scheme, self.host.trim(), self.port, self.username]).to_string()
    }

    pub(crate) fn restore_password(&mut self, db: &Db) {
        self.split_legacy_address();
        self.clear_password = false;
        let target = self.vault_target();
        let mut legacy = std::mem::take(&mut self.password);
        if legacy.is_empty() {
            if let Some(mut previous) = db.get_setting(LEGACY_KEY).ok().flatten()
                .and_then(|json| serde_json::from_str::<Self>(&json).ok())
            {
                previous.split_legacy_address();
                if previous.vault_target() == target {
                    legacy = previous.password;
                }
            }
        }
        if !self.password_saved && legacy.is_empty() { return; }
        match crate::credential_vault::get(db, VAULT_SCOPE, &target, Some(&legacy)) {
            Ok(password) => {
                self.password = password.unwrap_or_default();
                self.password_saved = !self.password.is_empty();
            }
            Err(_) => {
                self.password_saved |= !legacy.is_empty();
                log::warn!("Could not restore proxy password from the system credential store");
            }
        }
    }

    pub(crate) fn prepare_password(&mut self, previous: &Self) -> Result<()> {
        if self.host.contains('@') {
            return Err(Error::other("Enter the proxy login in the user name and password fields, not the host."));
        }
        if self.clear_password {
            self.password.clear();
            self.password_saved = false;
        } else if self.password.is_empty() {
            let keep = self.vault_target() == previous.vault_target();
            self.password_saved = keep && previous.password_saved;
            if keep {
                self.password.clone_from(&previous.password);
            }
        } else {
            self.password_saved = true;
        }
        Ok(())
    }

    pub(crate) fn persist_password(&mut self, db: &Db, previous: &Self) -> Result<()> {
        let target = self.vault_target();
        if self.clear_password {
            crate::credential_vault::set(db, VAULT_SCOPE, &target, None)?;
        } else if !self.password.is_empty()
            && (target != previous.vault_target() || self.password != previous.password)
        {
            crate::credential_vault::set(db, VAULT_SCOPE, &target, Some(&self.password))?;
        }
        self.clear_password = false;
        Ok(())
    }
}

/// The initial migration does not destroy old plaintext. Preserve the old
/// proxy record separately as part of rewriting settings without secrets.
pub(crate) fn preserve_legacy_password(db: &Db, key: &str) -> Result<()> {
    if db.get_setting(LEGACY_KEY)?.is_some() { return Ok(()); }
    let Some(proxy) = db.get_setting(key)?
        .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
        .and_then(|v| v.get("proxy").cloned())
        .and_then(|v| serde_json::from_value::<ProxySettings>(v).ok())
    else { return Ok(()); };
    if !proxy.password.is_empty() || proxy.host.contains('@') {
        db.set_setting(LEGACY_KEY, &serde_json::to_string(&proxy)?)?;
    }
    Ok(())
}

/// The proxy's URL, with its login (for "manual" mode with a host set).
pub fn url(p: &ProxySettings) -> Result<Option<url::Url>> {
    if p.mode != "manual" || p.host.trim().is_empty() {
        return Ok(None);
    }
    if !matches!(p.scheme.as_str(), "http" | "https" | "socks5" | "socks5h") {
        return Err(Error::other("Unknown proxy type"));
    }
    let mut u = address(p)?;
    if p.host.contains('@') || !u.username().is_empty() || u.password().is_some() {
        return Err(Error::other("Enter the proxy login in the user name and password fields, not the host."));
    }
    if !p.username.is_empty() {
        u.set_username(&p.username)
            .map_err(|_| Error::other("proxy user name can't be used"))?;
        u.set_password(Some(&p.password))
            .map_err(|_| Error::other("proxy password can't be used"))?;
    }
    Ok(Some(u))
}

/// `b` with the proxy setting applied.
pub fn apply(b: ClientBuilder, p: &ProxySettings) -> Result<ClientBuilder> {
    match p.mode.as_str() {
        "none" => Ok(b.no_proxy()),
        "manual" => {
            let Some(u) = url(p)? else {
                return Err(Error::other("enter the proxy's address"));
            };
            let mut proxy = Proxy::all(u.as_str())?;
            if !p.username.is_empty() && u.scheme().starts_with("http") {
                proxy = proxy.basic_auth(&p.username, &p.password);
            }
            proxy = proxy.no_proxy(reqwest::NoProxy::from_string(&p.bypass));
            Ok(b.proxy(proxy))
        }
        // reqwest follows the system proxy settings (and HTTP_PROXY / NO_PROXY ...) itself.
        _ => Ok(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_proxy_urls() {
        let mut p = ProxySettings {
            mode: "manual".into(),
            scheme: "socks5h".into(),
            host: "proxy.example.com".into(),
            port: 1080,
            username: "me".into(),
            password: "p@ss:word".into(),
            ..Default::default()
        };
        let u = url(&p).unwrap().unwrap();
        assert_eq!(u.scheme(), "socks5h");
        assert_eq!(u.host_str(), Some("proxy.example.com"));
        assert_eq!(u.port(), Some(1080));
        assert_eq!(u.username(), "me");
        assert!(apply(reqwest::Client::builder(), &p)
            .unwrap()
            .build()
            .is_ok());
        p.host = "http://10.0.0.2/".into();
        p.scheme = "http".into();
        p.username.clear();
        assert_eq!(url(&p).unwrap().unwrap().as_str(), "http://10.0.0.2:1080/");
        p.mode = "system".into();
        assert!(url(&p).unwrap().is_none());
        p.mode = "manual".into();
        p.host.clear();
        assert!(apply(reqwest::Client::builder(), &p).is_err());
    }

    #[test]
    fn password_round_trip_is_bound_to_the_proxy_account_and_can_be_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("proxy.db");
        let db = Db::open(&path).unwrap();
        let settings = serde_json::json!({"proxy": {
            "mode": "manual", "scheme": "http", "host": "proxy.example.org", "port": 8080,
            "username": "person", "password": "legacy-dummy"
        }});
        db.set_setting("app", &settings.to_string()).unwrap();
        let mut old: ProxySettings = serde_json::from_value(settings["proxy"].clone()).unwrap();
        old.restore_password(&db);
        assert_eq!(old.password, "legacy-dummy");
        assert!(old.password_saved);

        let mut masked = old.clone();
        masked.password.clear();
        let mut changed = masked.clone();
        changed.host = "another.example.org".into();
        changed.prepare_password(&old).unwrap();
        assert!(changed.password.is_empty());
        changed = masked.clone();
        changed.username = "someone-else".into();
        changed.prepare_password(&old).unwrap();
        assert!(changed.password.is_empty());
        masked.prepare_password(&old).unwrap();
        assert_eq!(masked.password, "legacy-dummy");

        preserve_legacy_password(&db, "app").unwrap();
        masked.password = "replacement-dummy".into();
        masked.persist_password(&db, &old).unwrap();
        masked.password.clear();
        masked.restore_password(&Db::open(&path).unwrap());
        assert_eq!(masked.password, "replacement-dummy");
        assert!(db.get_setting(LEGACY_KEY).unwrap().unwrap().contains("legacy-dummy"));
        assert!(!db.get_setting(LEGACY_KEY).unwrap().unwrap().contains("replacement-dummy"));

        masked.clear_password = true;
        let prior = masked.clone();
        masked.prepare_password(&prior).unwrap();
        masked.persist_password(&db, &prior).unwrap();
        masked.restore_password(&Db::open(&path).unwrap());
        assert!(masked.password.is_empty());
        assert!(!masked.password_saved);
    }

    #[test]
    fn legacy_inline_proxy_login_can_be_migrated_but_is_rejected_in_new_edits() {
        let mut p = ProxySettings {
            mode: "manual".into(),
            host: "http://legacy-user:d%40mmy@proxy.example.org".into(),
            ..Default::default()
        };
        assert!(p.prepare_password(&ProxySettings::default()).is_err());
        p.split_legacy_address();
        assert_eq!(p.host, "proxy.example.org");
        assert_eq!(p.username, "legacy-user");
        assert_eq!(p.password, "d@mmy");
    }

    /// Requests go to the proxy, with its login.
    #[tokio::test]
    async fn requests_go_through_the_proxy() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        let p = ProxySettings {
            mode: "manual".into(),
            scheme: "http".into(),
            host: "127.0.0.1".into(),
            port,
            username: "me".into(),
            password: "secret".into(),
            bypass: String::new(),
            ..Default::default()
        };
        let c = apply(reqwest::Client::builder(), &p)
            .unwrap()
            .build()
            .unwrap();
        let body = c
            .get("http://files.example.invalid/a.png")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(body, "ok");
        let req = seen.await.unwrap();
        assert!(
            req.starts_with("GET http://files.example.invalid/a.png"),
            "{req}"
        );
        // "me:secret"
        assert!(
            req.to_ascii_lowercase()
                .contains("proxy-authorization: basic bwu6c2vjcmv0"),
            "{req}"
        );
    }
}
