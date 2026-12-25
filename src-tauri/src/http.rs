//! Shared HTTP client: per-site rate gate, retry with backoff, session cookies
//! and a SQLite-backed JSON response cache that also serves stale data when
//! offline.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, COOKIE, RETRY_AFTER, SET_COOKIE};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde_json::Value;

use crate::db::{now, Db};
use crate::error::{Error, Result};
use crate::network_gate::{Lease, NetworkGate};
use crate::settings::Settings;
use crate::sites::{Family, SiteId};

pub const USER_AGENT: &str = concat!("StashDDL/", env!("CARGO_PKG_VERSION"));
const MAX_RETRIES: u32 = 4;

const NETWORK_PREFS: &str = "network_pause.v1";

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NetworkPrefs {
    pub(crate) paused: bool,
    pub(crate) allow_local_hydrus: bool,
}

pub struct Http {
    pub(crate) network: Arc<NetworkGate>,
    pub(crate) local_hydrus_network: Arc<NetworkGate>,
    network_prefs: parking_lot::Mutex<NetworkPrefs>,
    pub(crate) network_change: tokio::sync::Mutex<()>,
    /// Both clients are rebuilt when the proxy setting changes.
    clients: RwLock<Clients>,
    proxy: RwLock<crate::settings::ProxySettings>,
    db: Db,
    cookies: RwLock<HashMap<SiteId, String>>,
    /// Logged-in sessions on file hosts (e.g. MEGA's session ID), by host key.
    host_sessions: RwLock<HashMap<String, String>>,
    github_auth: RwLock<Option<HeaderValue>>,
    github_auth_change: parking_lot::Mutex<()>,
    bases: RwLock<HashMap<SiteId, String>>,
    gates: HashMap<SiteId, tokio::sync::Mutex<Instant>>,
    /// Minimum pause between API requests, per site (ms).
    min_interval_ms: HashMap<SiteId, AtomicU64>,
}

/// The API response keeps its lease until the body is fully consumed or
/// dropped. Guarding only the request headers would leave streaming open.
pub(crate) struct ApiResponse<'a> {
    lease: Lease<'a>,
    response: Response,
}

impl ApiResponse<'_> {
    pub(crate) fn status(&self) -> StatusCode {
        self.response.status()
    }

    pub(crate) async fn json<T: serde::de::DeserializeOwned>(mut self) -> Result<T> {
        Ok(self.lease.run(self.response.json()).await??)
    }

    pub(crate) fn headers(&self) -> &HeaderMap {
        self.response.headers()
    }

    pub(crate) async fn text(mut self) -> Result<String> {
        Ok(self.lease.run(self.response.text()).await??)
    }

    pub(crate) fn error_for_status(self) -> Result<Self> {
        Ok(Self { response: self.response.error_for_status()?, lease: self.lease })
    }

    pub(crate) async fn bytes_with_progress(
        mut self, expected: u64, mut report: impl FnMut(u64),
    ) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        while let Some(chunk) = self.lease.run(self.response.chunk()).await?? {
            if (bytes.len() as u64).saturating_add(chunk.len() as u64) > expected {
                return Err(Error::other("shared cache file exceeds its manifest size"));
            }
            bytes.extend_from_slice(&chunk);
            report(bytes.len() as u64);
        }
        if bytes.len() as u64 != expected {
            return Err(Error::other("shared cache file is shorter than its manifest size"));
        }
        Ok(bytes)
    }

    pub(crate) async fn bounded_bytes(mut self, limit: usize) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        while let Some(chunk) = self.lease.run(self.response.chunk()).await?? {
            if chunk.len() > limit.saturating_sub(bytes.len()) {
                return Err(Error::other("The response exceeds the allowed size."));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    pub(crate) async fn bytes(mut self) -> Result<Vec<u8>> {
        Ok(self.lease.run(self.response.bytes()).await??.to_vec())
    }
}

#[derive(Clone)]
struct Clients {
    client: reqwest::Client,
    /// For file downloads: no automatic gzip/brotli decoding, so Content-Length
    /// and Range offsets always refer to the real file bytes.
    dl_client: reqwest::Client,
}

impl Clients {
    fn build(proxy: &crate::settings::ProxySettings) -> Result<Self> {
        let p = |b| crate::proxy::apply(b, proxy);
        let client = p(reqwest::Client::builder())?
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .pool_max_idle_per_host(8)
            .build()?;
        let dl_client = p(reqwest::Client::builder())?
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(20))
            // A stalled transfer errors out and gets resumed with Range.
            .read_timeout(Duration::from_secs(45))
            .no_gzip()
            .no_brotli()
            .pool_max_idle_per_host(8)
            .build()?;
        Ok(Clients { client, dl_client })
    }
}

fn github_credential() -> keyring::Result<keyring::Entry> {
    keyring::Entry::new("The Argonaut", "GitHub API token")
}

fn github_auth_header(token: &str) -> Result<HeaderValue> {
    let token = token.trim();
    if token.is_empty() || token.len() > 512
        || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(Error::other("Enter a GitHub personal access token"));
    }
    let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| Error::other("Enter a GitHub personal access token"))?;
    value.set_sensitive(true);
    Ok(value)
}

impl Http {
    pub(crate) fn network_prefs(&self) -> NetworkPrefs {
        *self.network_prefs.lock()
    }

    // Call while holding network_change: restrictive changes take effect
    // before closing native browser windows or trying to save to SQLite.
    pub(crate) fn prepare_network_prefs(&self, blocked: Option<bool>, allow: Option<bool>) -> NetworkPrefs {
        let old = self.network_prefs();
        let prefs = NetworkPrefs {
            paused: blocked.unwrap_or(old.paused),
            allow_local_hydrus: allow.unwrap_or(old.allow_local_hydrus),
        };
        self.apply_network_prefs(NetworkPrefs {
            paused: old.paused || prefs.paused,
            allow_local_hydrus: old.allow_local_hydrus && prefs.allow_local_hydrus,
        });
        prefs
    }

    pub(crate) fn persist_network_prefs(&self, prefs: NetworkPrefs) -> Result<NetworkPrefs> {
        // An unwritable DB may keep the pause session-only, but never grants
        // a resume or a new local-Hydrus exception that was not saved.
        self.db.set_setting(NETWORK_PREFS, &serde_json::to_string(&prefs)?)?;
        self.apply_network_prefs(prefs);
        Ok(prefs)
    }

    fn apply_network_prefs(&self, prefs: NetworkPrefs) {
        self.network.set_paused(prefs.paused);
        self.local_hydrus_network.set_paused(prefs.paused && !prefs.allow_local_hydrus);
        *self.network_prefs.lock() = prefs;
    }

    #[cfg(test)]
    fn set_network_prefs(&self, blocked: Option<bool>, allow: Option<bool>) -> Result<NetworkPrefs> {
        self.persist_network_prefs(self.prepare_network_prefs(blocked, allow))
    }

    /// The client for API requests and pages.
    pub fn client(&self) -> reqwest::Client {
        self.clients.read().client.clone()
    }

    pub(crate) fn has_github_token(&self) -> bool {
        self.github_auth.read().is_some()
    }

    pub(crate) fn restore_github_token(&self) {
        if let Ok(entry) = github_credential() {
            self.restore_github_token_from(&entry);
        }
    }

    fn restore_github_token_from(&self, entry: &keyring::Entry) {
        match entry.get_password() {
            Ok(token) => {
                if let Ok(header) = github_auth_header(&token) {
                    *self.github_auth.write() = Some(header);
                }
            }
            Err(keyring::Error::NoEntry) => {}
            Err(_) => log::debug!("GitHub token credential store is unavailable"),
        }
    }

    pub(crate) fn set_github_token(&self, token: Option<&str>) -> Result<bool> {
        let entry = github_credential()
            .map_err(|_| Error::other("The system credential store is unavailable."))?;
        self.save_github_token(&entry, token)
    }

    fn save_github_token(&self, entry: &keyring::Entry, token: Option<&str>) -> Result<bool> {
        let header = token.map(github_auth_header).transpose()?;
        // Publish the new header only after storage succeeds. Serialize replacements and clears.
        let _change = self.github_auth_change.lock();
        match token {
            Some(token) => entry.set_password(token.trim()),
            None => match entry.delete_credential() {
                Err(keyring::Error::NoEntry) => Ok(()),
                result => result,
            },
        }
        .map_err(|_| Error::other("Couldn’t update the GitHub token in the system credential store. Check that it’s unlocked."))?;
        let active = header.is_some();
        *self.github_auth.write() = header;
        Ok(active)
    }

    #[cfg(test)]
    pub(crate) fn set_github_fixture_token(&self, token: Option<&str>) -> Result<()> {
        *self.github_auth.write() = token.map(github_auth_header).transpose()?;
        Ok(())
    }

    /// Apply credentials only to GitHub REST metadata, never downloads or other hosts.
    pub(crate) fn github_metadata(&self, url: &str) -> RequestBuilder {
        let mut req = self.client().get(url).header(ACCEPT, "application/vnd.github+json");
        if url.starts_with("https://api.github.com/repos/") {
            if let Some(auth) = self.github_auth.read().clone() {
                req = req.header(AUTHORIZATION, auth);
            }
        }
        req
    }

    /// The client for file downloads (no content decoding).
    pub fn dl_client(&self) -> reqwest::Client {
        self.clients.read().dl_client.clone()
    }

    /// For callers that do not use the site API's retry policy.
    pub(crate) async fn send(&self, req: RequestBuilder) -> Result<ApiResponse<'_>> {
        let mut lease = self.network.enter()?;
        let response = lease.run(req.send()).await??;
        Ok(ApiResponse { lease, response })
    }

    /// A client builder with the proxy setting applied, for clients of
    /// their own (separate cookies, no redirects, ...).
    pub fn builder(&self) -> Result<reqwest::ClientBuilder> {
        crate::proxy::apply(reqwest::Client::builder(), &self.proxy.read())
    }

    /// The proxy setting in use.
    pub fn proxy(&self) -> crate::settings::ProxySettings {
        self.proxy.read().clone()
    }

    pub fn new(db: Db) -> Result<Self> {
        let proxy = crate::settings::ProxySettings::default();
        let clients = Clients::build(&proxy)?;
        let gates = SiteId::ALL
            .iter()
            .map(|s| {
                (
                    *s,
                    tokio::sync::Mutex::new(Instant::now() - Duration::from_secs(10)),
                )
            })
            .collect();
        let prefs: NetworkPrefs = db.get_setting(NETWORK_PREFS)?
            .map(|value| serde_json::from_str(&value).unwrap_or(NetworkPrefs {
                paused: true,
                allow_local_hydrus: false,
            }))
            .unwrap_or_default();
        Ok(Http {
            network: Arc::new(NetworkGate::new(prefs.paused)),
            local_hydrus_network: Arc::new(NetworkGate::new(prefs.paused && !prefs.allow_local_hydrus)),
            network_prefs: parking_lot::Mutex::new(prefs),
            network_change: Default::default(),
            clients: RwLock::new(clients),
            proxy: RwLock::new(proxy),
            db,
            cookies: RwLock::new(HashMap::new()),
            host_sessions: RwLock::new(HashMap::new()),
            github_auth: RwLock::new(
                std::env::var("ARGONAUT_GITHUB_TOKEN").ok()
                    .and_then(|token| github_auth_header(&token).ok()),
            ),
            github_auth_change: Default::default(),
            bases: RwLock::new(HashMap::new()),
            gates,
            min_interval_ms: SiteId::ALL
                .iter()
                .map(|s| {
                    (
                        *s,
                        AtomicU64::new(crate::settings::SiteLimits::default_for(*s).api_gap_ms),
                    )
                })
                .collect(),
        })
    }

    pub fn apply_settings(&self, s: &Settings) {
        if *self.proxy.read() != s.proxy {
            match Clients::build(&s.proxy) {
                Ok(c) => {
                    *self.clients.write() = c;
                    *self.proxy.write() = s.proxy.clone();
                }
                // Checked before saving; keep the working clients.
                Err(e) => log::warn!("proxy setting not applied: {e}"),
            }
        }
        for site in SiteId::ALL {
            self.min_interval_ms[&site].store(s.limits(site).api_gap_ms, Ordering::Relaxed);
        }
        crate::external::set_gofile_spacing(s.gofile_spacing_secs);
        let mut bases = self.bases.write();
        bases.clear();
        for site in SiteId::ALL {
            if let Some(b) = s.base_urls.get(site.as_str()) {
                let b = b.trim().trim_end_matches('/');
                if b.starts_with("https://") || b.starts_with("http://") {
                    bases.insert(site, b.to_string());
                }
            }
        }
    }

    pub fn base(&self, site: SiteId) -> String {
        self.bases
            .read()
            .get(&site)
            .cloned()
            .unwrap_or_else(|| site.default_base().to_string())
    }

    /// Host of the site's base URL, e.g. "kemono.cr".
    pub fn host(&self, site: SiteId) -> String {
        let base = self.base(site);
        base.split("://")
            .nth(1)
            .unwrap_or(&base)
            .split('/')
            .next()
            .unwrap_or("")
            .to_string()
    }

    pub fn set_cookies(&self, site: SiteId, cookies: Option<String>) {
        let mut map = self.cookies.write();
        match cookies {
            Some(c) if !c.is_empty() => {
                map.insert(site, c);
            }
            _ => {
                map.remove(&site);
            }
        }
    }

    pub fn set_host_session(&self, host: &str, session: Option<String>) {
        let mut map = self.host_sessions.write();
        match session {
            Some(s) if !s.is_empty() => {
                map.insert(host.to_string(), s);
            }
            _ => {
                map.remove(host);
            }
        }
    }

    pub fn host_session(&self, host: &str) -> Option<String> {
        self.host_sessions.read().get(host).cloned()
    }

    /// The password that opened a passworded external link (see the
    /// `link_passwords` table).
    /// A small value kept across restarts (in the settings table, under
    /// `state:{key}`).
    pub fn stored(&self, key: &str) -> Option<String> {
        self.db
            .conn()
            .ok()?
            .query_row("SELECT value FROM settings WHERE key = ?1", [format!("state:{key}")], |r| r.get(0))
            .ok()
    }

    pub fn store(&self, key: &str, value: &str) {
        if let Ok(c) = self.db.conn() {
            let _ = c.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
                [format!("state:{key}"), value.to_string()],
            );
        }
    }

    pub fn link_password(&self, link: &str) -> Option<String> {
        self.db
            .conn()
            .ok()?
            .query_row(
                "SELECT password FROM link_passwords WHERE link = ?1",
                [link],
                |r| r.get(0),
            )
            .ok()
    }

    pub fn set_link_password(&self, link: &str, password: &str) {
        if let Ok(c) = self.db.conn() {
            let _ = c.execute(
                "INSERT OR REPLACE INTO link_passwords (link, password, found_at) VALUES (?1, ?2, ?3)",
                r2d2_sqlite::rusqlite::params![link, password, now()],
            );
        }
    }

    pub fn has_session(&self, site: SiteId) -> bool {
        self.cookies.read().contains_key(&site)
    }

    /// True when `url` belongs to one of the configured sites (or a subdomain).
    pub fn is_known_host(&self, url: &str) -> bool {
        let host = url
            .split("://")
            .nth(1)
            .and_then(|r| r.split(['/', '?', ':']).next())
            .unwrap_or("");
        SiteId::ALL.iter().any(|s| {
            let h = self.host(*s);
            !h.is_empty() && (host == h || host.ends_with(&format!(".{h}")))
        })
    }

    async fn gate(&self, site: SiteId) {
        let min = Duration::from_millis(self.min_interval_ms[&site].load(Ordering::Relaxed));
        let mut last = self.gates[&site].lock().await;
        let elapsed = last.elapsed();
        if elapsed < min {
            tokio::time::sleep(min - elapsed).await;
        }
        *last = Instant::now();
    }

    fn api_headers(&self, site: SiteId) -> HeaderMap {
        let mut h = HeaderMap::new();
        // The Kemono-family DDoS-Guard setup only lets JSON through to scripted
        // clients when they ask for text/css (documented on the site itself).
        let accept = match site.family() {
            Family::Kemono => "text/css",
            Family::OnlyHaven => "application/json",
        };
        h.insert(ACCEPT, HeaderValue::from_static(accept));
        if let Some(c) = self.cookies.read().get(&site) {
            if let Ok(v) = HeaderValue::from_str(c) {
                h.insert(COOKIE, v);
            }
        }
        h
    }

    /// Send an API request with rate limiting and retries. Non-2xx responses
    /// become `Error::Api` / `Error::Unauthorized`.
    pub(crate) async fn api(
        &self,
        site: SiteId,
        method: Method,
        url: &str,
        body: Option<&Value>,
    ) -> Result<ApiResponse<'_>> {
        self.api_with_cookie(site, method, url, body, None).await
    }

    /// Check a candidate login without replacing the cookie used by other requests.
    pub(crate) async fn api_with_cookie(
        &self,
        site: SiteId,
        method: Method,
        url: &str,
        body: Option<&Value>,
        candidate: Option<&str>,
    ) -> Result<ApiResponse<'_>> {
        let candidate = candidate.map(|cookie| {
            let mut header = HeaderValue::from_str(cookie).map_err(|_| Error::other("The new session cookie is invalid."))?;
            header.set_sensitive(true);
            Ok::<_, Error>(header)
        }).transpose()?;
        let mut lease = self.network.enter()?;
        let mut attempt = 0;
        loop {
            lease.run(self.gate(site)).await?;
            let mut headers = self.api_headers(site);
            if let Some(cookie) = &candidate { headers.insert(COOKIE, cookie.clone()); }
            let mut req: RequestBuilder = self
                .client()
                .request(method.clone(), url)
                .headers(headers);
            if let Some(b) = body {
                req = req.json(b);
            }
            let res = lease.run(req.send()).await?;
            match res {
                Ok(response) if response.status().is_success() => {
                    return Ok(ApiResponse { lease, response });
                }
                Ok(r) if retryable(r.status()) && attempt < MAX_RETRIES => {
                    let wait = r
                        .headers()
                        .get(RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse::<u64>().ok())
                        .map(Duration::from_secs)
                        .unwrap_or_else(|| backoff(attempt));
                    log::warn!(
                        "{} {} -> {}, retrying in {:?}",
                        site.as_str(),
                        url,
                        r.status(),
                        wait
                    );
                    drop(r);
                    lease.run(tokio::time::sleep(wait.min(Duration::from_secs(60)))).await?;
                }
                Ok(r) if candidate.is_some() && r.status() == StatusCode::UNAUTHORIZED => {
                    return Err(Error::Unauthorized(site.label().to_string()));
                }
                Ok(r) => return Err(lease.run(api_error(site, r)).await?),
                Err(e) if (e.is_connect() || e.is_timeout()) && attempt < MAX_RETRIES => {
                    log::warn!("{} {} failed ({e}), retrying", site.as_str(), url);
                    lease.run(tokio::time::sleep(backoff(attempt))).await?;
                }
                Err(e) => return Err(e.into()),
            }
            attempt += 1;
        }
    }

    /// GET JSON with the response cache. A fresh cached copy (younger than
    /// `ttl`) is returned without a request; if the request fails, a stale copy
    /// is used when there is one.
    pub async fn get_json(&self, site: SiteId, url: &str, ttl: Option<Duration>) -> Result<Value> {
        // Responses can differ when logged in, so the cache is keyed per session state.
        let key = format!("{}|{}|{}", site.as_str(), self.has_session(site) as u8, url);
        let cached = if ttl.is_some() {
            self.db.cache_get(&key)?
        } else {
            None
        };
        if let (Some(ttl), Some((body, fetched))) = (ttl, &cached) {
            if now() - fetched < ttl.as_secs() as i64 {
                if let Ok(v) = serde_json::from_slice(body) {
                    return Ok(v);
                }
            }
        }
        match self.fetch_bytes(site, url).await {
            Ok(bytes) => {
                let v: Value = serde_json::from_slice(&bytes)?;
                if ttl.is_some() {
                    self.db.cache_put(&key, &bytes)?;
                }
                Ok(v)
            }
            Err(
                e @ (Error::Http(_)
                | Error::NetworkPaused
                | Error::Api {
                    status: 500..=599, ..
                }),
            ) => match cached {
                Some((body, _)) => {
                    log::warn!("serving stale cache for {url}: {e}");
                    Ok(serde_json::from_slice(&body)?)
                }
                None => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    /// Explicit detail refresh: never serve stale data, and replace the
    /// normal HTTP cache so subsequent navigation cannot undo the refresh.
    pub async fn get_json_fresh(&self, site: SiteId, url: &str) -> Result<Value> {
        let key = format!("{}|{}|{}", site.as_str(), self.has_session(site) as u8, url);
        let bytes = self.fetch_bytes(site, url).await?;
        let value = serde_json::from_slice(&bytes)?;
        self.db.cache_put(&key, &bytes)?;
        Ok(value)
    }

    /// GET a page as text (HTML), cached like `get_json`.
    pub async fn get_text(&self, site: SiteId, url: &str, ttl: Duration) -> Result<String> {
        let key = format!("{}|{}|{}", site.as_str(), self.has_session(site) as u8, url);
        let cached = self.db.cache_get(&key)?;
        if let Some((body, fetched)) = &cached {
            if now() - fetched < ttl.as_secs() as i64 {
                return Ok(String::from_utf8_lossy(body).into_owned());
            }
        }
        match self.fetch_bytes(site, url).await {
            Ok(bytes) => {
                self.db.cache_put(&key, &bytes)?;
                Ok(String::from_utf8_lossy(&bytes).into_owned())
            }
            Err(e @ (Error::Http(_) | Error::NetworkPaused)) => match cached {
                Some((body, _)) => Ok(String::from_utf8_lossy(&body).into_owned()),
                None => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    async fn fetch_bytes(&self, site: SiteId, url: &str) -> Result<Vec<u8>> {
        let r = self.api(site, Method::GET, url, None).await?;
        let b = r.bytes().await?;
        crate::activity::received(b.len());
        Ok(b)
    }

    /// POST JSON and return the "name=value" cookie pairs the server set.
    pub async fn post_for_cookies(&self, site: SiteId, url: &str, body: &Value) -> Result<String> {
        let mut lease = self.network.enter()?;
        lease.run(self.gate(site)).await?;
        let mut headers = self.api_headers(site);
        headers.remove(COOKIE);
        let req = self.client().post(url).headers(headers).json(body);
        let r = lease.run(req.send()).await??;
        if r.status() == StatusCode::UNAUTHORIZED {
            return Err(Error::Unauthorized(site.label().to_string()));
        }
        if !r.status().is_success() {
            return Err(lease.run(api_error(site, r)).await?);
        }
        let cookies: Vec<String> = r
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|v| v.split(';').next())
            .map(|kv| kv.trim().to_string())
            // DDoS-Guard cookies are short-lived and not part of the session.
            .filter(|kv| !kv.is_empty() && !kv.starts_with("__ddg"))
            .collect();
        Ok(cookies.join("; "))
    }
}

fn retryable(s: StatusCode) -> bool {
    matches!(s.as_u16(), 429 | 500 | 502 | 503 | 504 | 520..=524)
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(1000 * 2u64.pow(attempt))
}

async fn api_error(site: SiteId, r: Response) -> Error {
    let status = r.status().as_u16();
    if status == 401 {
        // A session that stopped working: renewed with the saved password.
        crate::logins::lost(crate::logins::SITE, site.as_str());
        return Error::Unauthorized(site.label().to_string());
    }
    if status == 404 {
        return Error::NotFound;
    }
    let text = r.text().await.unwrap_or_default();
    let message = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| {
            v.get("error")
                .or_else(|| v.get("message"))
                .and_then(|m| m.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| text.chars().take(200).collect());
    Error::Api {
        site: site.label().to_string(),
        status,
        message,
    }
}

#[cfg(test)]
mod network_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn failed_settings_writes_never_open_network_gates() {
        let path = std::env::temp_dir().join(format!("stashddl-network-persistence-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::open(&path).unwrap();
        let http = Http::new(db.clone()).unwrap();
        db.conn().unwrap().execute_batch(
            "CREATE TRIGGER reject_network_prefs BEFORE INSERT ON settings
             WHEN NEW.key = 'network_pause.v1' BEGIN SELECT RAISE(FAIL, 'test write error'); END;"
        ).unwrap();
        assert!(http.set_network_prefs(Some(true), None).is_err());
        assert!(http.network_prefs().paused);
        assert!(http.network.enter().is_err());
        assert!(http.set_network_prefs(None, Some(true)).is_err());
        assert!(!http.network_prefs().allow_local_hydrus);
        assert!(http.local_hydrus_network.enter().is_err());
        assert!(http.set_network_prefs(Some(false), None).is_err());
        assert!(http.network_prefs().paused);
        assert!(http.network.enter().is_err());
        drop(http);
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn a_failed_candidate_cookie_never_replaces_the_working_mirror_session() {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let tmp = tempfile::tempdir().unwrap();
        let http = Http::new(Db::open(&tmp.path().join("test.db")).unwrap()).unwrap();
        let site = SiteId::Cumst;
        http.min_interval_ms[&site].store(0, Ordering::Relaxed);
        http.set_cookies(site, Some("session=fixture-current".into()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/validate", listener.local_addr().unwrap());
        let server = async {
            for (cookie, reply) in [
                ("session=fixture-candidate", "401 Unauthorized"),
                ("session=fixture-current", "200 OK"),
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = String::new();
                let mut reader = BufReader::new(&mut stream);
                loop {
                    let mut line = String::new();
                    assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" { break; }
                    request.push_str(&line);
                }
                let cookies: Vec<_> = request.lines().filter_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("cookie").then_some(value.trim())
                }).collect();
                assert_eq!(cookies, [cookie]);
                stream.write_all(format!("HTTP/1.1 {reply}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            }
        };
        let client = async {
            assert!(matches!(http.api_with_cookie(site, Method::GET, &url, None, Some("session=fixture-candidate")).await, Err(Error::Unauthorized(_))));
            assert!(http.api(site, Method::GET, &url, None).await.is_ok());
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(server, client);
        }).await.unwrap();
    }

    #[tokio::test]
    async fn pause_cancels_body_blocks_new_requests_and_survives_restart() {
        let path = std::env::temp_dir().join(format!("stashddl-network-pause-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::open(&path).unwrap();
        let http = Http::new(db.clone()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/metadata", listener.local_addr().unwrap());
        let client = reqwest::ClientBuilder::new().no_proxy().build().unwrap();
        let server = async {
            let (mut peer, _) = listener.accept().await.unwrap();
            let mut buf = [0; 4096];
            assert!(peer.read(&mut buf).await.unwrap() > 0);
            peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n[").await.unwrap();
            assert_eq!(peer.read(&mut buf).await.unwrap(), 0);
        };
        let client_work = async {
            let response = http.send(client.get(&url)).await.unwrap();
            let ((), body) = tokio::join!(
                async {
                    tokio::task::yield_now().await;
                    assert!(http.set_network_prefs(Some(true), None).unwrap().paused);
                },
                response.json::<Value>(),
            );
            assert!(matches!(body, Err(Error::NetworkPaused)));
            http.network.wait_for_idle().await;
            let restarted = Http::new(db.clone()).unwrap();
            assert!(matches!(restarted.send(client.get(&url)).await, Err(Error::NetworkPaused)));
            assert!(restarted.local_hydrus_network.enter().is_err());
            restarted.set_network_prefs(None, Some(true)).unwrap();
            assert!(restarted.local_hydrus_network.enter().is_ok());
            assert!(restarted.network.enter().is_err());
            restarted.set_network_prefs(Some(false), None).unwrap();
            assert!(restarted.network.enter().is_ok());
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(server, client_work);
        }).await.unwrap();
        drop(http);
        drop(db);
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod github_metadata_tests {
    use super::*;

    #[test]
    fn github_token_round_trips_through_vault_and_only_attaches_to_api_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("test.db")).unwrap();
        let http = Http::new(db.clone()).unwrap();
        let entry = keyring::Entry::new_with_credential(Box::new(keyring::mock::MockCredential::default()));
        http.save_github_token(&entry, None).unwrap();
        let metadata = "https://api.github.com/repos/The-Nautilus-Society/Argonaut/releases";
        assert!(http.github_metadata(metadata).build().unwrap().headers().get(AUTHORIZATION).is_none());

        http.save_github_token(&entry, Some(" github_pat_TEST_123 ")).unwrap();
        assert_eq!(entry.get_password().unwrap(), "github_pat_TEST_123");
        let restarted = Http::new(db).unwrap();
        restarted.restore_github_token_from(&entry);
        let req = restarted.github_metadata(metadata).build().unwrap();
        let auth = req.headers().get(AUTHORIZATION).unwrap();
        assert_eq!(auth, "Bearer github_pat_TEST_123");
        assert!(auth.is_sensitive());
        for url in [
            "https://api.github.com.example.com/repos/other/project",
            "http://api.github.com/repos/The-Nautilus-Society/Argonaut/releases",
            "https://github.com/The-Nautilus-Society/Argonaut/releases/download/testing/latest.json",
            "https://api.github.com/user",
        ] {
            assert!(http.github_metadata(url).build().unwrap().headers().get(AUTHORIZATION).is_none());
        }
        assert!(http.client().get(metadata).build().unwrap().headers().get(AUTHORIZATION).is_none());
        assert!(restarted.save_github_token(&entry, Some("invalid\nvalue")).is_err());
        assert_eq!(entry.get_password().unwrap(), "github_pat_TEST_123");
        assert!(restarted.has_github_token());
        restarted.save_github_token(&entry, None).unwrap();
        assert!(!restarted.has_github_token());
        assert!(matches!(entry.get_password(), Err(keyring::Error::NoEntry)));
    }
}
