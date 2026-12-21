//! Hydrus Network clients, reached through their Client API
//! (<https://hydrusnetwork.github.io/hydrus/client_api.html>).
//!
//! Any number of Hydrus clients can be set up, each with its own name,
//! address and access key, and all of them are watched at once: each has
//! a status (online, busy, offline, ...) that the window shows in the lower
//! left. A client is checked every half minute, and straight away when the
//! settings change or the user asks.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::Emitter;
use tokio::sync::Notify;

use crate::core::Core;
use crate::error::{Error, Result};

/// Header that carries the access key.
const KEY_HEADER: &str = "Hydrus-Client-API-Access-Key";
pub const DEFAULT_URL: &str = "http://127.0.0.1:45869";
/// The page (tab) in Hydrus that sent files are shown in.
pub const DEFAULT_PAGE: &str = "StashDDL";
/// How long one request may take before the client counts as unreachable.
const TIMEOUT: Duration = Duration::from_secs(15);
/// Slower than this, the client is up but busy (heavy database work,
/// imports, maintenance), and work for it should go slower.
const BUSY_MS: u64 = 2_500;
/// How often each client is checked.
const INTERVAL: Duration = Duration::from_secs(30);

/// Client API permissions StashDDL asks for, with what each is used for.
pub const PERMISSIONS: &[(u8, &str)] = &[
    (0, "import and edit URLs"),
    (1, "import and delete files"),
    (2, "edit file tags"),
    (3, "search for and fetch files"),
    (7, "edit file notes"),
    (11, "edit file times"),
    (13, "see local file paths"),
];

/// The Client API's "manage pages" permission.
pub const MANAGE_PAGES: u8 = 4;

/// One Hydrus client as set up in Settings.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HydrusClient {
    /// Fixed id, so creators and posts can point at a client that is renamed.
    pub id: String,
    pub name: String,
    /// The Client API address, e.g. `http://127.0.0.1:45869`.
    pub url: String,
    pub access_key: String,
    /// UI status only. Existing credential values never leave the backend.
    #[serde(skip_serializing_if = "is_false")]
    pub has_access_key: bool,
    /// The user explicitly chose to forget the key on save.
    #[serde(skip_serializing_if = "is_false")]
    pub clear_access_key: bool,
    pub enabled: bool,
    /// Tag service the tags go to (its service key); empty: "my tags".
    pub tag_service: String,
    /// Folders that hold Hydrus's file storage (`client_files`, or where
    /// its `fXX` folders were moved to), for reading files straight from
    /// disk. Optional: Hydrus says where they are when it can.
    pub storage_roots: Vec<String>,
    /// Local file domains new files go into (service keys); empty:
    /// Hydrus's default import domain ("my files").
    pub file_domains: Vec<String>,
    /// Per tag kind (see `TAG_KINDS`): its namespace and tag services, when
    /// not the defaults.
    pub tag_rules: std::collections::BTreeMap<String, TagRule>,
    /// Other configs for files from given sites and services (the fields
    /// above are the default config).
    pub presets: Vec<HydrusPreset>,
    /// Show files this config sends in a page (tab) of Hydrus, made when
    /// missing.
    pub page: bool,
    /// That page's name; empty: "StashDDL".
    pub page_name: String,
}

/// A config of a client for files from some sites and services: its own
/// file domains, tag service and tag rules. A file from several matching
/// configs goes through all of them (into each one's file domains, its
/// tags to each one's services).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HydrusPreset {
    pub id: String,
    pub name: String,
    /// Site ids ("cumst"); empty: any site.
    pub sites: Vec<String>,
    /// Services ("onlyfans"); empty: any service.
    pub services: Vec<String>,
    /// Empty: the default config's.
    pub file_domains: Vec<String>,
    /// Empty: the default config's.
    pub tag_service: String,
    pub tag_rules: std::collections::BTreeMap<String, TagRule>,
    /// Show files this config sends in a page (tab) of Hydrus.
    pub page: bool,
    /// That page's name; empty: "StashDDL".
    pub page_name: String,
}

impl HydrusPreset {
    /// For files from this site and service (a config with neither picked
    /// is used only when a creator is set to it).
    pub fn matches(&self, site: &str, service: &str) -> bool {
        (!self.sites.is_empty() || !self.services.is_empty())
            && (self.sites.is_empty() || self.sites.iter().any(|s| s == site))
            && (self.services.is_empty() || self.services.iter().any(|s| s == service))
    }
}

fn page_name(name: &str) -> String {
    match name.trim() {
        "" => DEFAULT_PAGE.into(),
        n => n.into(),
    }
}

/// Known kinds only, namespaces as Hydrus wants them, no empty rules.
fn normalize_tag_rules(rules: &mut std::collections::BTreeMap<String, TagRule>) {
    rules.retain(|k, _| tag_kind(k).is_some());
    for (k, r) in rules.iter_mut() {
        let kind = tag_kind(k).expect("kept above");
        r.namespace = r
            .namespace
            .as_deref()
            .map(|n| n.trim().trim_end_matches(':').trim().to_lowercase())
            .filter(|n| !kind.namespace.is_empty() && !n.is_empty() && n != kind.namespace);
        if let Some(v) = &mut r.services {
            let mut seen = std::collections::HashSet::new();
            v.retain(|s| !s.trim().is_empty() && seen.insert(s.clone()));
        }
    }
    rules.retain(|_, r| r.services.is_some() || r.namespace.is_some());
}

fn clean_keys(v: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    v.iter()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty() && seen.insert(k.clone()))
        .collect()
}

/// How one kind of tag is sent to a client.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TagRule {
    /// Tag services (keys) it goes to; `None`: the client's tag service;
    /// empty: not sent.
    pub services: Option<Vec<String>>,
    /// Its namespace, when not the usual one.
    pub namespace: Option<String>,
}

/// A kind of tag StashDDL sends.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagKind {
    pub id: &'static str,
    pub label: &'static str,
    /// Its usual namespace; empty: none, or one that can't be renamed.
    pub namespace: &'static str,
    /// Objective enough for a public tag repository (the PTR).
    pub public: bool,
    pub example: &'static str,
}

/// Every kind of tag, in the order Settings lists them.
pub const TAG_KINDS: &[TagKind] = &[
    TagKind {
        id: "creator id",
        label: "Creator id",
        namespace: "",
        public: true,
        example: "patreon id:43543630",
    },
    TagKind {
        id: "creator",
        label: "Creator name",
        namespace: "creator",
        public: false,
        example: "creator:some artist",
    },
    TagKind {
        id: "title",
        label: "Post title",
        namespace: "title",
        public: true,
        example: "title:my comic part 2",
    },
    TagKind {
        id: "post tags",
        label: "The post's own tags",
        namespace: "",
        public: false,
        example: "comic",
    },
    TagKind {
        id: "booru tags",
        label: "Booru tags (the boorus' posts of the file)",
        namespace: "",
        public: false,
        example: "character:nami",
    },
    TagKind {
        id: "booru mismatch",
        label: "Booru file MD5 mismatch",
        namespace: "stashddl",
        public: false,
        example: crate::boorus::HASH_MISMATCH_TAG,
    },
    TagKind {
        id: "filename",
        label: "Original filename",
        namespace: "filename",
        public: false,
        example: "filename:page 05",
    },
    TagKind {
        id: "page",
        label: "Page (from the filename)",
        namespace: "page",
        public: true,
        example: "page:5",
    },
    TagKind {
        id: "archive",
        label: "Archive and path inside it",
        namespace: "archive",
        public: false,
        example: "archive:pack.zip",
    },
    TagKind {
        id: "password",
        label: "Archive password",
        namespace: "password hex",
        public: false,
        example: "password hex:68756e74657232",
    },
    TagKind {
        id: "version",
        label: "Version (the word a file rule's twin line pairs it by)",
        namespace: "version",
        public: false,
        example: "version:black",
    },
    TagKind {
        id: "tag rules",
        label: "Your tag rules",
        namespace: "",
        public: false,
        example: "character:nami",
    },
    TagKind {
        id: "extra",
        label: "A creator's extra tags",
        namespace: "",
        public: false,
        example: "my tag",
    },
];

pub fn tag_kind(id: &str) -> Option<&'static TagKind> {
    TAG_KINDS.iter().find(|k| k.id == id)
}

impl std::fmt::Debug for HydrusClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HydrusClient").field("id", &self.id)
            .field("name", &self.name).field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

fn is_false(value: &bool) -> bool { !value }

impl Default for HydrusClient {
    fn default() -> Self {
        HydrusClient {
            id: String::new(),
            name: "Hydrus".into(),
            url: DEFAULT_URL.into(),
            access_key: String::new(),
            has_access_key: false,
            clear_access_key: false,
            enabled: true,
            tag_service: String::new(),
            storage_roots: Vec::new(),
            file_domains: Vec::new(),
            tag_rules: Default::default(),
            presets: Vec::new(),
            page: false,
            page_name: DEFAULT_PAGE.into(),
        }
    }
}

/// The Hydrus part of the settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HydrusSettings {
    pub clients: Vec<HydrusClient>,
    /// The client files go to unless a creator, post or site says otherwise.
    pub default_client: String,
    /// Send everything from My creators to Hydrus (the default client).
    pub always_push: bool,
    /// A file the user deleted in Hydrus isn't downloaded again.
    pub skip_deleted: bool,
    /// Deleting a file in StashDDL moves it to Hydrus's trash too.
    pub delete_in_hydrus: bool,
    /// A file trashed or deleted in Hydrus is deleted in StashDDL too
    /// (marked as deleted by you).
    pub delete_with_hydrus: bool,
    /// A file trashed or deleted in Hydrus is blocked (by its hash).
    pub block_hydrus_deleted: bool,
    /// A file no client is set to receive is still looked for in every
    /// enabled client, and not downloaded if one has it.
    pub check_all_clients: bool,
    /// "Import then clean up": delete StashDDL's copy once every client it
    /// goes to has the file (only while sending is on).
    pub clean_up: bool,
    /// Per-site defaults (site id → client ids; empty: none), over the
    /// default client and under a creator's or post's own pick.
    pub site_clients: std::collections::BTreeMap<String, Vec<String>>,
    /// Archives holding more than images and videos (PSD, PDF, project
    /// files…): "keep" them in StashDDL only, or also "import" them into
    /// Hydrus as they are. Their images and videos are sent either way.
    pub archive_other: String,
    /// Delete an archive of only images and videos once every client it
    /// goes to has what was inside (the extracted files stay).
    pub drop_media_archives: bool,
}

impl Default for HydrusSettings {
    fn default() -> Self {
        HydrusSettings {
            clients: Vec::new(),
            default_client: String::new(),
            always_push: false,
            skip_deleted: true,
            delete_in_hydrus: false,
            delete_with_hydrus: false,
            block_hydrus_deleted: false,
            check_all_clients: false,
            clean_up: false,
            site_clients: Default::default(),
            archive_other: "keep".into(),
            drop_media_archives: true,
        }
    }
}

const VAULT_SCOPE: &str = "hydrus-key";

fn vault_target(client: &HydrusClient) -> String {
    serde_json::json!([client.id, client.url]).to_string()
}

impl HydrusSettings {
    /// Keep old records intact during phase one. Load only a vault-verified key.
    pub(crate) fn load_access_keys(&mut self, db: &crate::db::Db) {
        for client in &mut self.clients {
            let legacy = std::mem::take(&mut client.access_key);
            match crate::credential_vault::get(db, VAULT_SCOPE, &vault_target(client), (!legacy.is_empty()).then_some(legacy.as_str())) {
                Ok(key) => client.access_key = key.unwrap_or_default(),
                Err(_) => log::warn!("A Hydrus access key could not be loaded from the system credential store"),
            }
            client.has_access_key = false;
            client.clear_access_key = false;
        }
    }

    /// A blank editor retains a key only for the same address.
    pub(crate) fn apply_access_key_edits(&mut self, db: &crate::db::Db, old: &Self) -> Result<()> {
        for client in &mut self.clients {
            let before = old.clients.iter().find(|c| c.id == client.id);
            let address_changed = before.is_some_and(|c| c.url != client.url);
            let previous_key = before.map(|c| c.access_key.as_str()).unwrap_or_default();
            if client.clear_access_key {
                crate::credential_vault::set(db, VAULT_SCOPE, &vault_target(client), None)?;
                client.access_key.clear();
            } else if client.access_key.is_empty() {
                if address_changed && !previous_key.is_empty() {
                    return Err(Error::other("Enter the Hydrus access key again when changing its address."));
                }
                client.access_key = previous_key.into();
            } else if client.access_key != previous_key || address_changed {
                crate::credential_vault::set(db, VAULT_SCOPE, &vault_target(client), Some(&client.access_key))?;
            }
            if address_changed {
                if let Some(previous) = before {
                    crate::credential_vault::set(db, VAULT_SCOPE, &vault_target(previous), None)?;
                }
            }
            client.has_access_key = false;
            client.clear_access_key = false;
        }
        for client in &old.clients {
            if !self.clients.iter().any(|c| c.id == client.id) {
                crate::credential_vault::set(db, VAULT_SCOPE, &vault_target(client), None)?;
            }
        }
        Ok(())
    }

    /// A legacy config without IDs needs the same vault identity after restart.
    pub(crate) fn fill_legacy_client_ids(&mut self) {
        for (i, c) in self.clients.iter_mut().enumerate() {
            if c.id.trim().is_empty() {
                c.id = format!("legacy-hydrus-{i}");
            }
        }
    }

    /// Ids for new clients, the default pointing at a client that exists,
    /// and trimmed addresses.
    pub fn normalize(&mut self) {
        for (i, c) in self.clients.iter_mut().enumerate() {
            if c.id.trim().is_empty() {
                c.id = new_id(i);
            }
            c.name = c.name.trim().to_string();
            if c.name.is_empty() {
                c.name = "Hydrus".into();
            }
            c.url = normalize_url(&c.url);
            c.access_key = c.access_key.trim().to_string();
            c.tag_service = c.tag_service.trim().to_string();
            c.storage_roots = c
                .storage_roots
                .iter()
                .map(|r| r.trim().to_string())
                .filter(|r| !r.is_empty())
                .collect();
            normalize_tag_rules(&mut c.tag_rules);
            c.file_domains = clean_keys(&c.file_domains);
            c.page_name = page_name(&c.page_name);
            for (j, p) in c.presets.iter_mut().enumerate() {
                if p.id.trim().is_empty() {
                    p.id = format!("{}-{}", new_id(i), j + 1);
                }
                p.name = p.name.trim().to_string();
                if p.name.is_empty() {
                    p.name = format!("Config {}", j + 1);
                }
                p.sites = clean_keys(&p.sites);
                p.services = clean_keys(&p.services);
                p.file_domains = clean_keys(&p.file_domains);
                p.tag_service = p.tag_service.trim().to_string();
                p.page_name = page_name(&p.page_name);
                normalize_tag_rules(&mut p.tag_rules);
            }
        }
        let ids: Vec<String> = self.clients.iter().map(|c| c.id.clone()).collect();
        for v in self.site_clients.values_mut() {
            let mut seen = std::collections::HashSet::new();
            v.retain(|id| ids.contains(id) && seen.insert(id.clone()));
        }
        if self.archive_other != "import" {
            self.archive_other = "keep".into();
        }
        if !self.clients.iter().any(|c| c.id == self.default_client) {
            self.default_client = self
                .clients
                .first()
                .map(|c| c.id.clone())
                .unwrap_or_default();
        }
    }
}

fn new_id(salt: usize) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("h{:x}{salt:x}", nanos)
}

/// `127.0.0.1:45869` -> `http://127.0.0.1:45869`, without a trailing slash.
/// A media page by name in a `get_pages` tree, file search pages first.
pub fn find_page_in(tree: &Value, name: &str) -> Option<String> {
    fn walk<'a>(v: &'a Value, name: &str, out: &mut Vec<&'a Value>) {
        if v.get("is_media_page").and_then(Value::as_bool) == Some(true)
            && v.get("name").and_then(Value::as_str).is_some_and(|n| n.trim() == name)
        {
            out.push(v);
        }
        for p in v.get("pages").and_then(Value::as_array).into_iter().flatten() {
            walk(p, name, out);
        }
    }
    let mut found = Vec::new();
    walk(tree, name.trim(), &mut found);
    found.sort_by_key(|p| p.get("page_type").and_then(Value::as_i64) != Some(6));
    found.first().and_then(|p| p.get("page_key")).and_then(Value::as_str).map(String::from)
}

pub fn normalize_url(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    if u.is_empty() {
        return DEFAULT_URL.into();
    }
    if u.contains("://") {
        u.to_string()
    } else {
        format!("http://{u}")
    }
}

/// A tag, file or rating service in a Hydrus client.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HydrusService {
    pub key: String,
    pub name: String,
    /// Hydrus's service type number (5 local tags, 0 tag repository, 2 local
    /// files, ...).
    pub kind: i64,
    pub kind_name: String,
    /// Tags can be sent to it (a local tag service or a tag repository).
    pub tag_service: bool,
    /// A shared tag repository (e.g. the PTR), as opposed to local tags.
    pub tag_repository: bool,
    /// A local file domain ("my files" and ones the user added).
    pub file_domain: bool,
}

/// What is known about a client right now.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HydrusStatus {
    pub id: String,
    pub name: String,
    /// "disabled", "checking", "online", "busy", "offline", "unauthorized"
    /// (no key, a wrong key, or missing permissions) or "error".
    pub state: String,
    pub message: String,
    pub api_version: Option<i64>,
    pub hydrus_version: Option<i64>,
    /// Name of the access key's entry in Hydrus.
    pub key_name: Option<String>,
    /// Permissions StashDDL needs that the key doesn't have.
    pub missing_permissions: Vec<String>,
    pub services: Vec<HydrusService>,
    pub latency_ms: Option<u64>,
    /// Unix time of the last check.
    pub checked_at: i64,
    /// Unix time the client was last seen online.
    pub online_since: Option<i64>,
    /// Library files waiting to be sent to this client.
    pub pending: i64,
    /// Library files this client has (sent, or it had them already).
    pub synced: i64,
    /// What the sender is doing right now, if anything.
    pub activity: String,
    /// Storage folders known (`fXX`) and how many of them can't be reached
    /// right now (unplugged drive, offline NAS).
    pub folders: i64,
    pub folders_unreachable: i64,
}

impl HydrusStatus {
    fn new(c: &HydrusClient, state: &str, message: impl Into<String>) -> Self {
        HydrusStatus {
            id: c.id.clone(),
            name: c.name.clone(),
            state: state.into(),
            message: message.into(),
            api_version: None,
            hydrus_version: None,
            key_name: None,
            missing_permissions: Vec::new(),
            services: Vec::new(),
            latency_ms: None,
            checked_at: now(),
            online_since: None,
            pending: 0,
            synced: 0,
            activity: String::new(),
            folders: 0,
            folders_unreachable: 0,
        }
    }
    pub fn is_online(&self) -> bool {
        matches!(self.state.as_str(), "online" | "busy")
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// The sender's progress for a client, shown with its status.
#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub pending: i64,
    pub synced: i64,
    pub activity: String,
    pub folders: i64,
    pub folders_unreachable: i64,
}

/// The clients' statuses, and the loop that keeps them current.
#[derive(Default)]
pub struct Hydrus {
    status: RwLock<HashMap<String, HydrusStatus>>,
    progress: RwLock<HashMap<String, Progress>>,
    wake: Notify,
    /// Wakes the sender (a download finished, settings changed).
    pub push_wake: Notify,
}

impl Hydrus {
    /// Statuses in the order of the settings' client list.
    pub fn statuses(&self, settings: &HydrusSettings) -> Vec<HydrusStatus> {
        let map = self.status.read();
        let progress = self.progress.read();
        settings
            .clients
            .iter()
            .map(|c| {
                let mut s = self.status_of(&map, c);
                if let Some(p) = progress.get(&c.id) {
                    s.pending = p.pending;
                    s.synced = p.synced;
                    s.activity = p.activity.clone();
                    s.folders = p.folders;
                    s.folders_unreachable = p.folders_unreachable;
                }
                s
            })
            .collect()
    }

    fn status_of(&self, map: &HashMap<String, HydrusStatus>, c: &HydrusClient) -> HydrusStatus {
        match map.get(&c.id) {
            Some(s) => {
                let mut s = s.clone();
                s.name = c.name.clone();
                if !c.enabled {
                    s.state = "disabled".into();
                    s.message = "Switched off".into();
                }
                s
            }
            None if !c.enabled => HydrusStatus::new(c, "disabled", "Switched off"),
            None => HydrusStatus::new(c, "checking", "Connecting…"),
        }
    }

    #[cfg(test)]
    pub fn set_online_for_test(&self, c: &HydrusClient) {
        self.status
            .write()
            .insert(c.id.clone(), HydrusStatus::new(c, "online", "test"));
    }

    /// Whether a client answered its last check (online or busy).
    pub fn is_online(&self, id: &str) -> bool {
        self.status.read().get(id).is_some_and(|s| s.is_online())
    }

    /// Whether a client's last check found it slow.
    pub fn is_busy(&self, id: &str) -> bool {
        self.status
            .read()
            .get(id)
            .is_some_and(|s| s.state == "busy")
    }

    /// Tag services the client reported at its last check.
    pub fn services(&self, id: &str) -> Vec<HydrusService> {
        self.status
            .read()
            .get(id)
            .map(|s| s.services.clone())
            .unwrap_or_default()
    }

    /// Mark a client offline right away (a request failed to connect) and
    /// check it again.
    pub fn lost(&self, id: &str, message: &str) {
        if let Some(s) = self.status.write().get_mut(id) {
            s.state = "offline".into();
            s.message = message.into();
            s.online_since = None;
        }
        self.recheck();
    }

    /// Update the sender's progress for a client; true when it changed.
    pub fn set_progress(&self, id: &str, f: impl FnOnce(&mut Progress)) -> bool {
        let mut map = self.progress.write();
        let p = map.entry(id.to_string()).or_default();
        let before = (
            p.pending,
            p.synced,
            p.activity.clone(),
            p.folders,
            p.folders_unreachable,
        );
        f(p);
        before
            != (
                p.pending,
                p.synced,
                p.activity.clone(),
                p.folders,
                p.folders_unreachable,
            )
    }

    /// Check every client now (settings changed, or the user asked).
    pub fn recheck(&self) {
        self.wake.notify_one();
    }
}

/// Connect directly, without sending the API key on redirects. Only an
/// explicitly loopback-only address can use Hydrus's self-signed certificate.
fn http(loopback: bool) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none());
    if loopback {
        builder = builder
            .resolve_to_addrs("localhost", &[([127, 0, 0, 1], 0).into(), (std::net::Ipv6Addr::LOCALHOST, 0).into()]);
    }
    Ok(builder
        .no_proxy()
        .danger_accept_invalid_certs(loopback)
        .connect_timeout(Duration::from_secs(5))
        .timeout(TIMEOUT)
        .user_agent(concat!("StashDDL/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

/// A connection to one client's Client API.
pub struct Api {
    pub(crate) network: Arc<crate::network_gate::NetworkGate>,
    http: reqwest::Client,
    base: String,
    key: String,
    name: String,
}

/// Exact hosts only. No hostname suffixes, LAN ranges or disguised redirects.
fn loopback_api(base: &str) -> bool {
    let Ok(url) = url::Url::parse(base) else { return false };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(addr)) => addr.is_loopback(),
        Some(url::Host::Ipv6(addr)) => addr.is_loopback(),
        None => false,
    }
}

#[cfg(test)]
#[test]
fn only_loopback_hydrus_can_be_exempted_from_pause() {
    for local in ["http://127.0.0.1:45869", "http://[::1]:45869", "https://localhost:45869"] {
        assert!(loopback_api(local), "{local}");
    }
    for remote in ["http://192.168.1.100:45869", "http://localhost.example.org", "http://localhost@remote.example.org", "https://10.0.0.5"] {
        assert!(!loopback_api(remote), "{remote}");
    }
}

impl Api {
    #[cfg(test)]
    pub fn new(c: &HydrusClient) -> Result<Self> {
        Self::with_gate(c, Arc::new(crate::network_gate::NetworkGate::new(false)), false)
    }

    pub(crate) fn for_core(core: &Core, c: &HydrusClient) -> Result<Self> {
        let loopback = loopback_api(&normalize_url(&c.url));
        let gate = if loopback { &core.http.local_hydrus_network } else { &core.http.network };
        Self::with_gate(c, gate.clone(), loopback)
    }

    fn with_gate(c: &HydrusClient, network: Arc<crate::network_gate::NetworkGate>, loopback: bool) -> Result<Self> {
        Ok(Api {
            http: http(loopback)?,
            network,
            base: normalize_url(&c.url),
            key: c.access_key.clone(),
            name: c.name.clone(),
        })
    }

    async fn get(&self, path: &str, query: &[(&str, String)], key: bool) -> Result<Value> {
        let mut req = self.http.get(format!("{}{path}", self.base)).query(query);
        if key {
            req = req.header(KEY_HEADER, &self.key);
        }
        self.send(req).await
    }

    /// A request for a file's bytes (`/get_files/file`), for streaming it on.
    pub fn thumbnail_request(&self, hash: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}/get_files/thumbnail", self.base))
            .query(&[("hash", hash)])
            .header(KEY_HEADER, &self.key)
    }

    pub fn file_request(&self, hash: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}/get_files/file", self.base))
            .query(&[("hash", hash)])
            .header(KEY_HEADER, &self.key)
    }

    async fn post_json(&self, path: &str, body: &Value) -> Result<Value> {
        let req = self
            .http
            .post(format!("{}{path}", self.base))
            .header(KEY_HEADER, &self.key)
            .json(body);
        self.send(req).await
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<Value> {
        let mut network = self.network.enter()?;
        let resp = network.run(req.send()).await?.map_err(|e| {
            if e.is_connect() || e.is_timeout() {
                Error::Unreachable(format!("{} can't be reached at {}", self.name, self.base))
            } else {
                Error::from(e)
            }
        })?;
        let status = resp.status();
        let body = network.run(resp.text()).await??;
        if !status.is_success() {
            let message = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(String::from))
                .unwrap_or_else(|| body.chars().take(300).collect());
            return Err(match status.as_u16() {
                401 | 403 | 419 => {
                    Error::Unauthorized(format!("{}: {}", self.name, message.trim()))
                }
                code => Error::Api {
                    site: self.name.clone(),
                    status: code,
                    message,
                },
            });
        }
        if body.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&body).map_err(|_| {
            Error::Other(format!(
                "{} at {} didn't answer like a Hydrus Client API",
                self.name, self.base
            ))
        })
    }

    /// What the client knows about these files (at most a few dozen at a
    /// time), by SHA-256.
    pub async fn file_states(&self, hashes: &[String]) -> Result<Vec<FileState>> {
        let v = self
            .get(
                "/get_files/file_metadata",
                &[
                    ("hashes", serde_json::to_string(hashes)?),
                    ("include_services_object", "false".into()),
                    ("include_notes", "false".into()),
                ],
                true,
            )
            .await?;
        Ok(parse_file_states(&v))
    }

    /// Move files to Hydrus's trash.
    pub async fn delete_files(&self, hashes: &[String]) -> Result<()> {
        self.post_json(
            "/add_files/delete_files",
            &serde_json::json!({ "hashes": hashes, "reason": "deleted in StashDDL" }),
        )
        .await?;
        Ok(())
    }

    /// Every file in Hydrus's trash (SHA-256).
    pub async fn trashed_hashes(&self) -> Result<Vec<String>> {
        let v = self
            .get(
                "/get_files/search_files",
                &[
                    ("tags", r#"["system:everything"]"#.into()),
                    // The trash's service key is the bytes of "trash".
                    ("file_service_key", "7472617368".into()),
                    ("return_hashes", "true".into()),
                    ("return_file_ids", "false".into()),
                ],
                true,
            )
            .await?;
        Ok(v.get("hashes")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|h| h.as_str().map(str::to_ascii_lowercase)).collect())
            .unwrap_or_default())
    }

    /// The same by MD5 (Gofile gives only that); the answer names each
    /// file's SHA-256 when Hydrus has it.
    pub async fn file_states_md5(&self, md5s: &[String]) -> Result<Vec<FileState>> {
        // file_metadata takes only SHA-256: map the MD5s first. Ones Hydrus
        // has never seen are left out.
        let v = self
            .get(
                "/get_files/file_hashes",
                &[
                    ("hashes", serde_json::to_string(md5s)?),
                    ("source_hash_type", "md5".into()),
                    ("desired_hash_type", "sha256".into()),
                ],
                true,
            )
            .await?;
        let sha256s: Vec<String> = v
            .get("hashes")
            .and_then(Value::as_object)
            .map(|o| o.values().filter_map(Value::as_str).map(str::to_lowercase).collect())
            .unwrap_or_default();
        if sha256s.is_empty() {
            return Ok(Vec::new());
        }
        self.file_states(&sha256s).await
    }

    /// The URLs Hydrus has for each file (by SHA-256).
    pub async fn known_urls(&self, hashes: &[String]) -> Result<HashMap<String, Vec<String>>> {
        let v = self
            .get(
                "/get_files/file_metadata",
                &[
                    ("hashes", serde_json::to_string(hashes)?),
                    ("include_services_object", "false".into()),
                    ("include_notes", "false".into()),
                ],
                true,
            )
            .await?;
        Ok(v.get("metadata")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter_map(|m| {
                let hash = m.get("hash").and_then(Value::as_str)?.to_lowercase();
                let urls = m
                    .get("known_urls")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                Some((hash, urls))
            })
            .collect())
    }

    /// A file's MD5, if Hydrus has seen the file.
    pub async fn md5_of(&self, sha256: &str) -> Result<Option<String>> {
        let v = self
            .get(
                "/get_files/file_hashes",
                &[
                    ("hash", sha256.to_string()),
                    ("source_hash_type", "sha256".into()),
                    ("desired_hash_type", "md5".into()),
                ],
                true,
            )
            .await?;
        Ok(v.get("hashes")
            .and_then(Value::as_object)
            .and_then(|o| o.values().filter_map(Value::as_str).next())
            .map(str::to_lowercase))
    }

    /// What Hydrus knows about a URL's files: `(status, sha256)`, status 2
    /// "already in db" (or 1), 3 "previously deleted".
    pub async fn url_files(&self, url: &str) -> Result<Vec<(i64, String)>> {
        let v = self
            .get("/add_urls/get_url_files", &[("url", url.to_string())], true)
            .await?;
        Ok(v.get("url_file_statuses")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter_map(|x| {
                let status = x.get("status").and_then(Value::as_i64)?;
                let hash = x.get("hash").and_then(Value::as_str)?.to_lowercase();
                (hash.len() == 64).then_some((status, hash))
            })
            .collect())
    }

    /// Each file's modified times per web domain (seconds), as Hydrus has them.
    pub async fn modified_times(
        &self,
        hashes: &[String],
    ) -> Result<HashMap<String, HashMap<String, i64>>> {
        let v = self
            .get(
                "/get_files/file_metadata",
                &[
                    ("hashes", serde_json::to_string(hashes)?),
                    ("include_services_object", "false".into()),
                    ("include_notes", "false".into()),
                ],
                true,
            )
            .await?;
        Ok(parse_modified_times(&v))
    }

    /// Set a file's modified time for a web domain.
    pub async fn set_modified_time(&self, hash: &str, domain: &str, secs: i64) -> Result<()> {
        self.post_json(
            "/edit_times/set_time",
            &serde_json::json!({
                "hashes": [hash],
                "timestamp": secs,
                "timestamp_type": 0,
                "domain": domain,
            }),
        )
        .await?;
        Ok(())
    }

    /// The key of the media page named `name` (searched through pages of
    /// pages), if one is open.
    pub async fn find_page(&self, name: &str) -> Result<Option<String>> {
        let v = self.get("/manage_pages/get_pages", &[], true).await?;
        Ok(find_page_in(v.get("pages").unwrap_or(&Value::Null), name))
    }

    /// Make a file search page named `name` holding `hashes`, without
    /// switching to it. Returns its key.
    pub async fn new_page(&self, name: &str, hashes: &[String]) -> Result<String> {
        let v = self
            .post_json(
                "/manage_pages/new_page",
                &serde_json::json!({ "page_type": 6, "page_name": name, "focus_page": false, "hashes": hashes }),
            )
            .await?;
        v.get("page_key")
            .and_then(Value::as_str)
            .map(String::from)
            .ok_or_else(|| Error::Other("Hydrus didn't say which page it made".into()))
    }

    /// Append files to a page (404 when the page is gone).
    pub async fn add_to_page(&self, page_key: &str, hashes: &[String]) -> Result<()> {
        self.post_json("/manage_pages/add_files", &serde_json::json!({ "page_key": page_key, "hashes": hashes }))
            .await
            .map(|_| ())
    }

    /// Import a file Hydrus can read from disk (same computer), into the
    /// given local file domains (none: Hydrus's default).
    pub async fn add_file_path(&self, path: &str, domains: &[String]) -> Result<Imported> {
        let mut body = serde_json::json!({ "path": path });
        if !domains.is_empty() {
            body["file_service_keys"] = serde_json::json!(domains);
        }
        let v = self.post_json("/add_files/add_file", &body).await?;
        Ok(Imported::from(&v))
    }

    /// Import a file by sending its bytes (Hydrus on another computer).
    /// The domains go in the query, as the body is the file.
    pub async fn add_file_stream(
        &self,
        body: reqwest::Body,
        domains: &[String],
    ) -> Result<Imported> {
        let mut url = format!("{}/add_files/add_file", self.base);
        if !domains.is_empty() {
            let keys = serde_json::to_string(domains).unwrap_or_default();
            url.push_str(&format!(
                "?file_service_keys={}",
                urlencoding::encode(&keys)
            ));
        }
        // Uploads can be large: no overall time limit, only for connecting.
        let req = self
            .http
            .post(url)
            .header(KEY_HEADER, &self.key)
            .header("Content-Type", "application/octet-stream")
            .timeout(Duration::from_secs(3600))
            .body(body);
        let v = self.send(req).await?;
        Ok(Imported::from(&v))
    }

    /// Add files Hydrus has to more local file domains.
    pub async fn migrate_files(&self, hashes: &[String], domains: &[String]) -> Result<()> {
        if hashes.is_empty() || domains.is_empty() {
            return Ok(());
        }
        self.post_json(
            "/add_files/migrate_files",
            &serde_json::json!({ "hashes": hashes, "file_service_keys": domains }),
        )
        .await?;
        Ok(())
    }

    /// Add tags to a file, on several tag services at once.
    pub async fn add_tags(
        &self,
        hash: &str,
        by_service: &std::collections::BTreeMap<String, Vec<String>>,
    ) -> Result<()> {
        if by_service.values().all(Vec::is_empty) {
            return Ok(());
        }
        self.post_json(
            "/add_tags/add_tags",
            &serde_json::json!({
                "hashes": [hash],
                "service_keys_to_tags": by_service,
            }),
        )
        .await
        .map(|_| ())
    }

    /// Take tags off a file on local tag services.
    pub async fn remove_tags(
        &self,
        hash: &str,
        by_service: &std::collections::BTreeMap<String, Vec<String>>,
    ) -> Result<()> {
        let actions: serde_json::Map<String, Value> = by_service
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| (k.clone(), serde_json::json!({ "1": v })))
            .collect();
        if actions.is_empty() {
            return Ok(());
        }
        self.post_json(
            "/add_tags/add_tags",
            &serde_json::json!({
                "hashes": [hash],
                "service_keys_to_actions_to_tags": actions,
            }),
        )
        .await
        .map(|_| ())
    }

    /// Mark two files as alternates of each other (versions of the same
    /// thing, both kept), as Hydrus's duplicates system knows them.
    pub async fn set_alternates(&self, a: &str, b: &str) -> Result<()> {
        self.post_json(
            "/manage_file_relationships/set_file_relationships",
            &serde_json::json!({
                "relationships": [{
                    "hash_a": a,
                    "hash_b": b,
                    "relationship": 3,
                    "do_default_content_merge": false,
                }]
            }),
        )
        .await
        .map(|_| ())
    }

    pub async fn associate_urls(&self, hash: &str, urls: &[String]) -> Result<()> {
        if urls.is_empty() {
            return Ok(());
        }
        self.post_json(
            "/add_urls/associate_url",
            &serde_json::json!({ "urls_to_add": urls, "hashes": [hash] }),
        )
        .await
        .map(|_| ())
    }

    /// Add notes, keeping notes the user changed in Hydrus: an existing note
    /// of the same name is only extended when the new text continues it.
    pub async fn set_notes(
        &self,
        hash: &str,
        notes: &serde_json::Map<String, Value>,
    ) -> Result<()> {
        if notes.is_empty() {
            return Ok(());
        }
        self.post_json(
            "/add_notes/set_notes",
            &serde_json::json!({
                "hash": hash,
                "notes": notes,
                "merge_cleverly": true,
                "extend_existing_note_if_possible": true,
                // 1: leave an existing, different note alone.
                "conflict_resolution": 1,
            }),
        )
        .await
        .map(|_| ())
    }

    /// Where Hydrus keeps one file on disk.
    pub async fn file_path(&self, hash: &str) -> Result<Option<String>> {
        let v = self
            .get("/get_files/file_path", &[("hash", hash.to_string())], true)
            .await?;
        Ok(v.get("path").and_then(Value::as_str).map(String::from))
    }

    /// Hydrus's storage locations and the `fXX` folders each holds (newer
    /// Hydrus versions only; `None` when the call isn't there).
    pub async fn storage_locations(&self) -> Result<Option<Vec<(String, Vec<String>)>>> {
        let v = match self
            .get("/get_files/local_file_storage_locations", &[], true)
            .await
        {
            Ok(v) => v,
            Err(Error::Api { status: 404, .. }) | Err(Error::Api { status: 400, .. }) => {
                return Ok(None)
            }
            Err(e) => return Err(e),
        };
        let Some(list) = v.get("locations").and_then(Value::as_array) else {
            return Ok(None);
        };
        Ok(Some(
            list.iter()
                .filter_map(|l| {
                    let path = l.get("path").and_then(Value::as_str)?.to_string();
                    let prefixes = l
                        .get("prefixes")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(String::from)
                                .collect()
                        })
                        .unwrap_or_default();
                    Some((path, prefixes))
                })
                .collect(),
        ))
    }

    /// `(api version, hydrus version)`; needs no key.
    pub async fn api_version(&self) -> Result<(i64, Option<i64>)> {
        let v = self.get("/api_version", &[], false).await?;
        let api = v.get("version").and_then(Value::as_i64).ok_or_else(|| {
            Error::Other(format!(
                "{} at {} didn't answer like a Hydrus Client API",
                self.name, self.base
            ))
        })?;
        Ok((api, v.get("hydrus_version").and_then(Value::as_i64)))
    }

    /// The access key's name and the needed permissions it lacks.
    pub async fn verify_key(&self) -> Result<(Option<String>, Vec<String>)> {
        if self.key.is_empty() {
            return Err(Error::Unauthorized(format!(
                "{}: no access key yet",
                self.name
            )));
        }
        let v = self.get("/verify_access_key", &[], true).await?;
        let everything = v
            .get("permits_everything")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let have: Vec<i64> = v
            .get("basic_permissions")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default();
        let missing = if everything {
            Vec::new()
        } else {
            PERMISSIONS
                .iter()
                .filter(|(n, _)| !have.contains(&(*n as i64)))
                .map(|(_, what)| what.to_string())
                .collect()
        };
        let name = v
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| v.get("human_description").and_then(Value::as_str))
            .map(String::from);
        Ok((name, missing))
    }

    /// The client's services (tag services, file domains, ratings, ...).
    pub async fn services(&self) -> Result<Vec<HydrusService>> {
        let v = self.get("/get_services", &[], true).await?;
        Ok(parse_services(&v))
    }

    /// Ask Hydrus for a new access key. Only answers while the user has
    /// Hydrus's "add from api request" dialog open (services > review
    /// services > client api > add).
    pub async fn request_access(&self, name: &str) -> Result<String> {
        // Also "manage pages", for configs that show files in a page; not
        // required, so keys made before don't count as lacking it.
        let mut perms: Vec<u8> = PERMISSIONS.iter().map(|(n, _)| *n).collect();
        perms.push(MANAGE_PAGES);
        let v = self
            .get(
                "/request_new_permissions",
                &[
                    ("name", name.to_string()),
                    ("basic_permissions", serde_json::to_string(&perms)?),
                ],
                false,
            )
            .await
            .map_err(|e| match e {
                Error::Unauthorized(_) | Error::Api { .. } => Error::Other(format!(
                    "{} didn't accept the request. In Hydrus, open services → review services → \
                     client api → add → from api request, then try again while that window is open. ({e})",
                    self.name
                )),
                e => e,
            })?;
        v.get("access_key")
            .and_then(Value::as_str)
            .map(String::from)
            .ok_or_else(|| Error::Other("Hydrus didn't send an access key".into()))
    }

    /// A full check: version, key and permissions, services, and how fast it
    /// answers.
    pub async fn check(&self, c: &HydrusClient) -> HydrusStatus {
        let mut s = HydrusStatus::new(c, "checking", "");
        let t = Instant::now();
        match self.api_version().await {
            Ok((api, hydrus)) => {
                s.api_version = Some(api);
                s.hydrus_version = hydrus;
            }
            Err(e) => {
                s.state = "offline".into();
                s.message = match e {
                    Error::Unreachable(_) => "Not running, or can't be reached".into(),
                    e => e.to_string(),
                };
                return s;
            }
        }
        match self.verify_key().await {
            Ok((name, missing)) => {
                s.key_name = name;
                s.missing_permissions = missing;
            }
            Err(Error::Unauthorized(m)) => {
                s.state = "unauthorized".into();
                s.message = if c.access_key.is_empty() {
                    "No access key: use Request access in Settings".into()
                } else {
                    format!("Access key not accepted ({m})")
                };
                return s;
            }
            Err(e) => {
                s.state = "error".into();
                s.message = e.to_string();
                return s;
            }
        }
        let services = self.services().await;
        let ms = t.elapsed().as_millis() as u64;
        s.latency_ms = Some(ms);
        match services {
            Ok(list) => s.services = list,
            Err(e) => {
                s.state = "error".into();
                s.message = e.to_string();
                return s;
            }
        }
        if !s.missing_permissions.is_empty() {
            s.state = "unauthorized".into();
            s.message = format!(
                "The access key can't {}: allow it in Hydrus (review services → client api)",
                s.missing_permissions.join(", ")
            );
        } else if ms > BUSY_MS {
            s.state = "busy".into();
            s.message = format!(
                "Answering slowly ({:.1} s): Hydrus is busy",
                ms as f64 / 1000.0
            );
        } else {
            s.state = "online".into();
            s.message = match s.hydrus_version {
                Some(v) => format!("Connected · Hydrus v{v}"),
                None => "Connected".into(),
            };
        }
        s
    }
}

/// What a Hydrus client knows about one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileState {
    pub hash: String,
    /// "present" (in its local files), "trashed", "deleted" (was there, the
    /// user removed it) or "absent" (never imported).
    pub state: &'static str,
    /// File extension with the dot (".jpg"), as Hydrus stores it.
    pub ext: Option<String>,
}

/// `time_modified_details` of each file: web domains (and "local", the
/// file's own time on disk) to seconds.
pub fn parse_modified_times(v: &Value) -> HashMap<String, HashMap<String, i64>> {
    let mut out = HashMap::new();
    for m in v
        .get("metadata")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let Some(hash) = m.get("hash").and_then(Value::as_str) else {
            continue;
        };
        let times: HashMap<String, i64> = m
            .get("time_modified_details")
            .and_then(Value::as_object)
            .map(|o| {
                o.iter()
                    .filter_map(|(k, t)| t.as_f64().map(|t| (k.clone(), t as i64)))
                    .collect()
            })
            .unwrap_or_default();
        out.insert(hash.to_lowercase(), times);
    }
    out
}

fn parse_file_states(v: &Value) -> Vec<FileState> {
    let list = v
        .get("metadata")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    list.iter()
        .filter_map(|m| {
            let hash = m.get("hash").and_then(Value::as_str)?.to_lowercase();
            let known = m.get("file_id").is_some_and(|x| !x.is_null());
            let flag = |k: &str| m.get(k).and_then(Value::as_bool).unwrap_or(false);
            let state = if !known {
                "absent"
            } else if flag("is_trashed") {
                "trashed"
            } else if flag("is_local") {
                "present"
            } else if flag("is_deleted") {
                "deleted"
            } else {
                "absent"
            };
            let ext = m
                .get("ext")
                .and_then(Value::as_str)
                .filter(|e| !e.is_empty())
                .map(|e| {
                    if e.starts_with('.') {
                        e.to_string()
                    } else {
                        format!(".{e}")
                    }
                });
            Some(FileState { hash, state, ext })
        })
        .collect()
}

/// Hydrus's answer to an import.
#[derive(Debug, Clone)]
pub struct Imported {
    /// 1 imported, 2 already there, 3 deleted before (not imported again),
    /// 4 failed, 7 vetoed (the import options turned it down).
    pub status: i64,
    pub hash: Option<String>,
    pub note: String,
}

impl From<&Value> for Imported {
    fn from(v: &Value) -> Self {
        Imported {
            status: v.get("status").and_then(Value::as_i64).unwrap_or(4),
            hash: v
                .get("hash")
                .and_then(Value::as_str)
                .map(|h| h.to_lowercase()),
            note: v
                .get("note")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
        }
    }
}

/// Services from `/get_services`, in both of its answer formats: the newer
/// `{"services": {key: {name, type, type_pretty}}}` and the older lists
/// grouped by kind (`{"local_tags": [{name, service_key, type, ...}]}`).
fn parse_services(v: &Value) -> Vec<HydrusService> {
    let mut out: Vec<HydrusService> = Vec::new();
    let mut add = |key: &str, s: &Value| {
        if key.is_empty() || out.iter().any(|x| x.key == key) {
            return;
        }
        let kind = s.get("type").and_then(Value::as_i64).unwrap_or(-1);
        out.push(HydrusService {
            key: key.to_string(),
            tag_service: matches!(kind, 0 | 5),
            tag_repository: kind == 0,
            file_domain: kind == 2,
            name: s
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(key)
                .to_string(),
            kind,
            kind_name: s
                .get("type_pretty")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        });
    };
    if let Some(map) = v.get("services").and_then(Value::as_object) {
        for (key, s) in map {
            add(key, s);
        }
    } else if let Some(groups) = v.as_object() {
        for list in groups.values().filter_map(Value::as_array) {
            for s in list {
                let key = s.get("service_key").and_then(Value::as_str).unwrap_or("");
                add(key, s);
            }
        }
    }
    out.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
    out
}

/// Check one client and remember the result. Status messages go to the
/// window when something changed.
async fn check_one(core: &Arc<Core>, c: HydrusClient) {
    let mut s = match Api::for_core(core, &c) {
        Ok(api) if api.network.is_paused() => return,
        Ok(api) => api.check(&c).await,
        Err(e) => HydrusStatus::new(&c, "error", e.to_string()),
    };
    if Api::for_core(core, &c).is_ok_and(|api| api.network.is_paused()) {
        return;
    }
    let changed = {
        let mut map = core.hydrus.status.write();
        let prev = map.get(&c.id);
        s.online_since = if s.is_online() {
            prev.and_then(|p| p.online_since.filter(|_| p.is_online()))
                .or(Some(s.checked_at))
        } else {
            None
        };
        let changed = prev.is_none_or(|p| p.state != s.state || p.message != s.message);
        if changed {
            log::info!("hydrus {}: {} ({})", c.name, s.state, s.message);
        }
        map.insert(c.id.clone(), s);
        changed
    };
    if changed {
        emit_status(core);
    }
}

pub fn emit_status(core: &Arc<Core>) {
    let list = core.hydrus.statuses(&core.settings().hydrus);
    let _ = core.app.emit("hydrus-status", list);
}

/// Check one client now and return its status (Settings → Test connection,
/// also for a client that isn't saved yet).
pub async fn test(core: &Arc<Core>, c: HydrusClient) -> Result<HydrusStatus> {
    let api = Api::for_core(core, &c)?;
    if api.network.is_paused() { return Err(Error::NetworkPaused); }
    let s = api.check(&c).await;
    // A saved client: show the fresh result everywhere.
    if core
        .settings()
        .hydrus
        .clients
        .iter()
        .any(|x| x.id == c.id && x == &c)
    {
        core.hydrus.status.write().insert(c.id.clone(), s.clone());
        emit_status(core);
    }
    Ok(s)
}

/// Keep every enabled client's status current.
pub fn spawn(core: Arc<Core>) {
    tauri::async_runtime::spawn(async move {
        loop {
            let settings = core.settings().hydrus;
            // Forget clients that were removed.
            let ids: Vec<&str> = settings.clients.iter().map(|c| c.id.as_str()).collect();
            let removed = {
                let mut map = core.hydrus.status.write();
                let before = map.len();
                map.retain(|id, _| ids.contains(&id.as_str()));
                before != map.len()
            };
            if removed {
                emit_status(&core);
            }
            let checks = settings
                .clients
                .iter()
                .filter(|c| c.enabled)
                .cloned()
                .map(|c| {
                    let core = core.clone();
                    async move { check_one(&core, c).await }
                });
            futures_util::future::join_all(checks).await;
            // Storage folders: found again after a move, counted when a
            // drive is unplugged. Only folder checks, so it runs offline too.
            for c in settings.clients.iter().filter(|c| c.enabled) {
                let (core2, c2) = (core.clone(), c.clone());
                let r =
                    tokio::task::spawn_blocking(move || crate::hydrus_store::refresh(&core2, &c2))
                        .await;
                if let Ok(Ok(r)) = r {
                    if core
                        .hydrus
                        .set_progress(&c.id, |p| (p.folders, p.folders_unreachable) = r)
                    {
                        emit_status(&core);
                    }
                }
            }
            core.hydrus.push_wake.notify_one();
            tokio::select! {
                _ = tokio::time::sleep(INTERVAL) => {}
                _ = core.hydrus.wake.notified() => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn normalizes_settings() {
        assert_eq!(
            normalize_url(" 127.0.0.1:45869/ "),
            "http://127.0.0.1:45869"
        );
        assert_eq!(normalize_url("https://nas:45869"), "https://nas:45869");
        assert_eq!(normalize_url(""), DEFAULT_URL);
        let mut s = HydrusSettings {
            clients: vec![
                HydrusClient {
                    name: "  ".into(),
                    ..Default::default()
                },
                HydrusClient {
                    id: "x".into(),
                    name: "NAS".into(),
                    ..Default::default()
                },
            ],
            default_client: "gone".into(),
            ..Default::default()
        };
        s.normalize();
        assert!(!s.clients[0].id.is_empty());
        assert_eq!(s.clients[0].name, "Hydrus");
        assert_eq!(s.clients[1].id, "x");
        assert_eq!(s.default_client, s.clients[0].id);
    }

    #[test]
    fn reads_both_service_formats() {
        let new = serde_json::json!({"services": {
            "6c6f63616c2074616773": {"name": "my tags", "type": 5, "type_pretty": "local tag service"},
            "ptr": {"name": "public tag repository", "type": 0, "type_pretty": "hydrus tag repository"}
        }});
        let s = parse_services(&new);
        assert_eq!(s.len(), 2);
        assert!(s.iter().all(|x| x.tag_service));
        assert!(s.iter().any(|x| x.tag_repository && x.key == "ptr"));
        let old = serde_json::json!({
            "local_tags": [{"name": "my tags", "service_key": "6c6f63616c2074616773", "type": 5, "type_pretty": "local tag service"}],
            "local_files": [{"name": "my files", "service_key": "6c6f63616c2066696c6573", "type": 2, "type_pretty": "local file domain"}]
        });
        let s = parse_services(&old);
        assert_eq!(s.len(), 2);
        assert_eq!(s.iter().filter(|x| x.tag_service).count(), 1);
    }

    #[tokio::test]
    async fn hydrus_transport_stops_at_redirect_for_both_client_modes() {
        // Synthetic HTTP response; no accounts or remote hosts involved.
        for loopback in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                let _ = stream.read(&mut request).await.unwrap();
                stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /another-server\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            });
            let response = http(loopback).unwrap().get(format!("http://{address}"))
                .send().await.unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::FOUND);
            server.await.unwrap();
        }
    }

    /// A pretend Hydrus that answers the calls a check makes.
    async fn fake_hydrus(slow_ms: u64, perms: &'static str) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
                    let keyed = req
                        .to_ascii_lowercase()
                        .contains("hydrus-client-api-access-key: good");
                    let (code, body) = if path.starts_with("/api_version") {
                        (200, r#"{"version": 80, "hydrus_version": 640}"#.to_string())
                    } else if !keyed {
                        (
                            403,
                            r#"{"error": "Invalid access key!", "status_code": 403}"#.to_string(),
                        )
                    } else if path.starts_with("/verify_access_key") {
                        (
                            200,
                            format!(
                                r#"{{"name": "stashddl", "basic_permissions": {perms}, "human_description": "x"}}"#
                            ),
                        )
                    } else if path.starts_with("/get_services") {
                        tokio::time::sleep(Duration::from_millis(slow_ms)).await;
                        (200, r#"{"services": {"6c6f63616c2074616773": {"name": "my tags", "type": 5, "type_pretty": "local tag service"}}}"#.to_string())
                    } else {
                        (404, "{}".to_string())
                    };
                    let resp = format!(
                        "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("127.0.0.1:{}", addr.port())
    }

    fn client(url: String, key: &str) -> HydrusClient {
        HydrusClient {
            id: "t".into(),
            name: "Test".into(),
            url,
            access_key: key.into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn checks_a_client() {
        let all = "[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]";
        let url = fake_hydrus(0, all).await;
        let c = client(url.clone(), "good");
        let s = Api::new(&c).unwrap().check(&c).await;
        assert_eq!(s.state, "online", "{}", s.message);
        assert_eq!(s.api_version, Some(80));
        assert_eq!(s.hydrus_version, Some(640));
        assert_eq!(s.services.len(), 1);

        let c = client(url.clone(), "bad");
        let s = Api::new(&c).unwrap().check(&c).await;
        assert_eq!(s.state, "unauthorized");

        let c = client(url, "");
        let s = Api::new(&c).unwrap().check(&c).await;
        assert_eq!(s.state, "unauthorized");
        assert!(s.message.contains("No access key"));

        let c = client(fake_hydrus(0, "[0, 3]").await, "good");
        let s = Api::new(&c).unwrap().check(&c).await;
        assert_eq!(s.state, "unauthorized");
        assert!(s.missing_permissions.iter().any(|p| p == "edit file tags"));

        let c = client(fake_hydrus(BUSY_MS + 300, all).await, "good");
        let s = Api::new(&c).unwrap().check(&c).await;
        assert_eq!(s.state, "busy");

        // Nothing listening.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let c = client(format!("127.0.0.1:{port}"), "good");
        let s = Api::new(&c).unwrap().check(&c).await;
        assert_eq!(s.state, "offline");
    }
}

#[cfg(test)]
mod page_tests {
    #[test]
    fn finds_a_media_page_by_name_in_nested_pages() {
        let tree = serde_json::json!({
            "name": "top", "page_key": "top", "page_type": 10, "is_media_page": false,
            "pages": [
                { "name": "StashDDL", "page_key": "watch", "page_type": 9, "is_media_page": true },
                { "name": "pages", "page_key": "pp", "page_type": 10, "is_media_page": false, "pages": [
                    { "name": "StashDDL", "page_key": "search", "page_type": 6, "is_media_page": true }
                ]},
                { "name": "Other", "page_key": "o", "page_type": 6, "is_media_page": true }
            ]
        });
        assert_eq!(super::find_page_in(&tree, "StashDDL").as_deref(), Some("search"));
        assert_eq!(super::find_page_in(&tree, "pages"), None);
        assert_eq!(super::find_page_in(&tree, "Missing"), None);
    }
}
