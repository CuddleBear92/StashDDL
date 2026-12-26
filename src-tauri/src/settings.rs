use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::error::Result;

const KEY: &str = "app";
pub(crate) static LEGACY_SETTINGS_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
const BOORU_KEY_SCOPE: &str = "booru-key";
// A settings response reveals only that a key is set, never its value.
pub(crate) const BOORU_KEY_SAVED: &str = "<stored in system credential vault>";
/// Keep the most recent original settings that could not be read in full.
const RECOVERY_KEY: &str = "app.settings_recovery";

/// Check each field independently. These structs use serde defaults for
/// missing fields, so a field rejected by this build need not erase the rest.
fn recover_fields<T: serde::de::DeserializeOwned + Default>(
    mut fields: serde_json::Map<String, serde_json::Value>,
) -> T {
    fields.retain(|key, value| {
        let field = serde_json::Value::Object([(key.clone(), value.clone())].into_iter().collect());
        serde_json::from_value::<T>(field).is_ok()
    });
    serde_json::from_value(serde_json::Value::Object(fields)).unwrap_or_default()
}

fn recover_settings(json: &str) -> Settings {
    let Ok(serde_json::Value::Object(mut fields)) = serde_json::from_str(json) else {
        return Settings::default();
    };
    // Also salvage nested preferences without dropping an entire section.
    fn recover_section<T: serde::de::DeserializeOwned + serde::Serialize + Default>(
        fields: &mut serde_json::Map<String, serde_json::Value>,
        name: &str,
    ) {
        if let Some(value @ serde_json::Value::Object(_)) = fields.get_mut(name) {
            if serde_json::from_value::<T>(value.clone()).is_err() {
                if let serde_json::Value::Object(section) = value.take() {
                    *value = serde_json::to_value(recover_fields::<T>(section))
                        .unwrap_or(serde_json::Value::Null);
                }
            }
        }
    }
    recover_section::<ProxySettings>(&mut fields, "proxy");
    recover_section::<crate::boorus::BooruSettings>(&mut fields, "boorus");
    recover_section::<crate::hydrus::HydrusSettings>(&mut fields, "hydrus");
    recover_fields(fields)
}
pub const DEFAULT_CREATOR_TEMPLATE: &str = "{service}/{creator}";
/// The earlier default (by site): installs that downloaded with it keep it.
const OLD_CREATOR_TEMPLATE: &str = "{site}/{service}/{creator}";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Root folder that all downloads go under.
    pub download_root: String,
    /// Creator folder, relative to `download_root`.
    /// Placeholders: {site} {service} {creator} {creator_id}
    pub creator_template: String,
    /// Post folder, relative to the creator folder. Empty = files go straight
    /// into the creator folder.
    /// Placeholders: {post_id} {title} {date} {year} {month}
    pub post_template: String,
    /// File name. Placeholders: {index} {filename} {stem} {ext} {post_id} {title} {date} {hash}
    pub file_template: String,
    /// Write a `post.json` with title, text and metadata next to each post's files.
    pub write_metadata: bool,
    /// Report broken posts to their site for re-import: files its server
    /// won't give, files another site's copy has, dead download links.
    pub report_broken: bool,
    /// Keyboard and mouse-wheel shortcuts changed from their defaults
    /// (action id → binding such as "Ctrl+Wheel" or "F"; "" turns one off).
    /// The defaults live in the frontend (lib/shortcuts.ts).
    pub shortcuts: std::collections::BTreeMap<String, String>,
    /// Reverse the wheel direction for file navigation and picture zoom independently.
    pub viewer_reverse_wheel_nav: bool,
    pub viewer_reverse_wheel_zoom: bool,
    /// Boorus: looking files up, accounts, sending to Hydrus.
    pub boorus: crate::boorus::BooruSettings,
    /// How dates are shown in the app: system | iso | dmy-dot | dmy-slash |
    /// mdy | mon-d-y | d-mon-y. Display only: folder and file names keep
    /// `{date}` as YYYY-MM-DD.
    pub date_format: String,
    /// Reopen the last internal page at launch instead of Home.
    pub remember_last_page: bool,
    /// Prefer the original site's URL instead of a shareable Argonaut app link.
    pub copy_site_links: bool,
    /// Animate decorative UI in a visible window even when it loses focus.
    pub keep_background_animations: bool,
    pub max_concurrent_downloads: usize,
    pub paused: bool,
    /// How long after its last check a followed creator is checked again
    /// for new posts, in hours. Each creator keeps its own timestamp, so a
    /// restart or an update doesn't check them all again.
    pub check_interval_hours: u64,
    /// Check every followed creator when the app starts, whenever they were
    /// last checked.
    pub check_all_on_startup: bool,
    /// Download speed limit for all downloads together, in `speed_limit_unit`;
    /// 0 = no limit.
    pub speed_limit: f64,
    /// "MB/s" (megabytes) or "Mbit/s" (megabits).
    pub speed_limit_unit: String,
    /// Minimum gap between API calls to one site, in milliseconds.
    pub api_min_interval_ms: u64,
    /// Thumbnail disk cache cap.
    pub thumb_cache_mb: u64,
    /// Limit for stored post data (titles, text, file lists); downloaded
    /// posts are kept regardless.
    #[serde(default = "default_post_cache_mb")]
    pub post_cache_mb: u64,
    /// Days before a stored post is checked with its site again (in the
    /// background, when it's opened). 0: never on its own.
    #[serde(default = "default_post_recheck_days")]
    pub post_recheck_days: u64,
    /// Following a creator also follows their linked accounts (the same
    /// person on other platforms), and unfollowing unfollows them.
    #[serde(default = "yes")]
    pub follow_linked_accounts: bool,
    /// Read every known creator's linked accounts slowly in the background
    /// (followed creators' are read regardless).
    #[serde(default = "yes")]
    pub map_linked_accounts: bool,
    /// Download reviewed creator links and blacklists from Argonaut-Cache.
    #[serde(default = "yes")]
    pub sync_shared_creator_links: bool,
    /// Domain overrides, e.g. {"kemono": "https://kemono.cr"}. These sites move
    /// domains every so often, so this is user-editable.
    pub base_urls: HashMap<String, String>,
    /// Look for a new release on startup.
    pub auto_check_updates: bool,
    /// Install a new release by itself as soon as it's published (after
    /// running downloads finish), e.g. while away from the computer.
    pub auto_install_updates: bool,
    /// "stable" (releases) or "testing" (test builds of feature/testing, and
    /// releases). Testing is opt-in, even on a testing build.
    pub update_channel: String,
    /// Back up the database before installing an update.
    pub update_backups: bool,
    /// Opt into a slower detached, credential-scrubbed update backup.
    pub update_backups_sanitize: bool,
    /// How many of those backups to keep.
    pub update_backups_keep: u32,
    /// Downloaded videos play muted in place of the thumbnail on post cards
    /// (creator pages, feeds). Off by default: many videos at once is heavy.
    pub card_videos: bool,
    /// Most card videos playing at once; 0 means no limit.
    pub card_videos_max: u32,
    /// Allow inline video previews on post detail pages (at most one at a time).
    pub post_videos: bool,
    /// Per-file attachment limit for drag-and-drop, in MiB. Zero is unlimited.
    pub drag_file_limit_mb: u32,
    /// Least seconds between Gofile API requests; each wait adds up to
    /// three random seconds.
    pub gofile_spacing_secs: u32,
    /// The status panel in the sidebar: network speed, background jobs,
    /// downloads, database holds.
    pub status_panel: bool,
    /// Speeds in bits (Mb/s) instead of bytes (MB/s).
    pub status_bits: bool,
    /// The panel's expanded view shows the app's CPU and memory use.
    pub status_system: bool,
    /// Sites switched off: hidden from the app, followed creators not checked.
    pub disabled_sites: Vec<String>,
    /// "site:service" pairs hidden from search and feeds (e.g. "kemono:discord").
    pub hidden_services: Vec<String>,
    /// Order of sites in the sidebar (site ids); sites not listed go last.
    pub site_order: Vec<String>,
    /// How often site favorites/bookmarks are re-read (hours).
    pub favorites_refresh_hours: u64,
    /// Follow creators favorited on a site automatically.
    pub auto_follow_favorites: bool,
    /// When auto-following, also download their existing posts.
    pub auto_follow_backfill: bool,
    /// Download posts favorited on a site automatically.
    pub auto_download_favorite_posts: bool,
    /// Per-site request limits chosen by the user (site id -> limits). Sites
    /// not listed use `SiteLimits::default_for`.
    pub site_limits: HashMap<String, SiteLimits>,
    /// Put a `stashddl://` link file in each post and creator folder.
    pub write_link_files: bool,
    /// Delete an archive once it was extracted (its folder keeps the post
    /// counted as downloaded). Off by default.
    pub delete_archives_after_extract: bool,
    /// Warm image and GIF thumbnails after extracting, instead of on first browse.
    pub warm_extracted_thumbnails: bool,
    /// Download files the post links to on MEGA, Google Drive, catbox,
    /// pixeldrain and Dropbox.
    pub download_external_links: bool,
    /// When a post has the same video in several resolutions (names that
    /// differ only by "1080p", "4K", ...), download only the highest.
    pub skip_lower_resolutions: bool,
    /// Downloaded images larger than this (MB) get a small copy as their
    /// thumbnail instead of the file itself (0: always the file).
    pub small_thumb_over_mb: f64,
    /// Download sources switched off (site ids for the sites' own file
    /// servers, host keys for external hosts). Their files are skipped; the
    /// sites are still used to list creators and posts.
    pub disabled_sources: Vec<String>,
    /// Hosts left out of the log of unsupported link hosts.
    pub ignored_link_hosts: Vec<String>,
    /// Also download files only an earlier version of a post had (into the
    /// post folder's "Earlier versions"). Off: they're only downloaded when
    /// the current file can't be had.
    pub download_earlier_versions: bool,
    /// Get each file from whichever site has the same post (same file,
    /// same post, same creator) and capacity, spreading downloads over the
    /// sites' servers.
    pub share_download_load: bool,
    /// Read favorite and followed creators' posts in the background (slowly)
    /// for the links they hold.
    pub scan_creator_links: bool,
    /// How every connection the app makes goes out.
    pub proxy: ProxySettings,
    /// Hydrus Network clients to send files and metadata to.
    pub hydrus: crate::hydrus::HydrusSettings,
}

/// The network proxy for all of the app's connections (site APIs,
/// downloads, file hosts, thumbnails, playback of remote media, updates).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProxySettings {
    /// "system": the computer's proxy settings (Windows/macOS) or the
    /// HTTP_PROXY / HTTPS_PROXY / ALL_PROXY variables, if any (the default);
    /// "none": always connect directly; "manual": the proxy below.
    pub mode: String,
    /// "http", "https", "socks5" (names looked up locally) or "socks5h"
    /// (names looked up by the proxy).
    pub scheme: String,
    pub host: String,
    pub port: u16,
    /// Optional login for the proxy.
    pub username: String,
    pub password: String,
    /// Non-secret reference to a password stored in the OS vault.
    pub password_saved: bool,
    /// Only set by an explicit removal in the Settings form.
    pub clear_password: bool,
    /// Hosts that connect directly, comma separated (`localhost`,
    /// `.example.com`, `192.168.0.0/16`).
    pub bypass: String,
}

impl std::fmt::Debug for ProxySettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxySettings").field("mode", &self.mode).finish_non_exhaustive()
    }
}

impl Default for ProxySettings {
    fn default() -> Self {
        ProxySettings {
            mode: "system".into(),
            scheme: "http".into(),
            host: String::new(),
            port: 8080,
            username: String::new(),
            password: String::new(),
            password_saved: false,
            clear_password: false,
            bypass: "localhost, 127.0.0.1, ::1".into(),
        }
    }
}

/// How hard StashDDL may hit one site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteLimits {
    /// Files downloading from this site at once (also capped by the per-server limit).
    pub max_files: usize,
    /// Minimum pause between starting files, and after one finishes (ms).
    pub file_gap_ms: u64,
    /// Minimum pause between API/page requests (ms).
    pub api_gap_ms: u64,
}

impl SiteLimits {
    /// Defaults. Pawchive's admin has banned heavy scrapers, so it gets one
    /// file at a time with a pause between files and requests.
    pub fn default_for(site: crate::sites::SiteId) -> Self {
        match site {
            crate::sites::SiteId::Pawchive => SiteLimits {
                max_files: 1,
                file_gap_ms: 1500,
                api_gap_ms: 1500,
            },
            _ => SiteLimits {
                max_files: 3,
                file_gap_ms: 0,
                api_gap_ms: 350,
            },
        }
    }

    fn clamped(self) -> Self {
        SiteLimits {
            max_files: self.max_files.clamp(1, 16),
            file_gap_ms: self.file_gap_ms.min(600_000),
            api_gap_ms: self.api_gap_ms.clamp(50, 600_000),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            download_root: String::new(),
            // By platform, not by site: the same creator's posts from
            // Kemono, Pawchive, Coomer and cum.st share one folder (post
            // folders carry the platform's own post ID).
            creator_template: DEFAULT_CREATOR_TEMPLATE.into(),
            post_template: "{date} {title} [{post_id}]".into(),
            file_template: "{index} {filename}".into(),
            write_metadata: true,
            report_broken: false,
            shortcuts: Default::default(),
            viewer_reverse_wheel_nav: false,
            viewer_reverse_wheel_zoom: false,
            boorus: Default::default(),
            date_format: "system".into(),
            remember_last_page: false,
            copy_site_links: false,
            keep_background_animations: false,
            max_concurrent_downloads: 3,
            paused: false,
            check_interval_hours: 24,
            check_all_on_startup: false,
            speed_limit: 0.0,
            speed_limit_unit: "MB/s".into(),
            api_min_interval_ms: 350,
            thumb_cache_mb: 2048,
            post_cache_mb: default_post_cache_mb(),
            post_recheck_days: default_post_recheck_days(),
            follow_linked_accounts: true,
            map_linked_accounts: true,
            sync_shared_creator_links: true,
            base_urls: HashMap::new(),
            auto_check_updates: true,
            auto_install_updates: false,
            update_channel: "stable".into(),
            update_backups: true,
            update_backups_sanitize: false,
            update_backups_keep: 5,
            card_videos: false,
            card_videos_max: 0,
            post_videos: true,
            drag_file_limit_mb: 0,
            gofile_spacing_secs: 5,
            status_panel: true,
            status_bits: false,
            status_system: true,
            disabled_sites: Vec::new(),
            hidden_services: Vec::new(),
            site_order: Vec::new(),
            favorites_refresh_hours: 6,
            auto_follow_favorites: false,
            auto_follow_backfill: false,
            auto_download_favorite_posts: false,
            site_limits: HashMap::new(),
            write_link_files: true,
            delete_archives_after_extract: false,
            warm_extracted_thumbnails: false,
            download_external_links: true,
            skip_lower_resolutions: true,
            small_thumb_over_mb: 5.0,
            disabled_sources: Vec::new(),
            ignored_link_hosts: crate::sources::DEFAULT_IGNORED_HOSTS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            download_earlier_versions: false,
            share_download_load: true,
            scan_creator_links: true,
            proxy: ProxySettings::default(),
            hydrus: Default::default(),
        }
    }
}

impl Settings {
    /// All sites in the user's chosen order.
    pub fn ordered_sites(&self) -> Vec<crate::sites::SiteId> {
        let mut sites = crate::sites::SiteId::ALL.to_vec();
        let rank = |s: &crate::sites::SiteId| {
            self.site_order
                .iter()
                .position(|o| o == s.as_str())
                .unwrap_or(usize::MAX)
        };
        // Stable sort keeps the default order for sites the user never moved.
        sites.sort_by_key(rank);
        sites
    }

    /// The request limits in force for a site.
    pub fn limits(&self, site: crate::sites::SiteId) -> SiteLimits {
        self.site_limits
            .get(site.as_str())
            .copied()
            .unwrap_or_else(|| SiteLimits::default_for(site))
            .clamped()
    }

    /// The download speed limit in bytes per second (0 = no limit).
    pub fn speed_limit_bytes(&self) -> u64 {
        if !self.speed_limit.is_finite() || self.speed_limit <= 0.0 {
            return 0;
        }
        let per_unit = if self.speed_limit_unit == "Mbit/s" {
            125_000.0
        } else {
            1_000_000.0
        };
        // At least 10 KB/s, so a typo can't stall downloads for good.
        ((self.speed_limit * per_unit) as u64).max(10_000)
    }

    pub fn site_enabled(&self, site: crate::sites::SiteId) -> bool {
        !self.disabled_sites.iter().any(|s| s == site.as_str())
    }

    pub fn service_hidden(&self, site: crate::sites::SiteId, service: &str) -> bool {
        let key = format!("{}:{}", site.as_str(), service);
        self.hidden_services.contains(&key)
    }

    /// Services of a site that are shown (None when nothing is hidden).
    pub fn visible_services(&self, site: crate::sites::SiteId) -> Option<Vec<&'static str>> {
        let all = site.services();
        let shown: Vec<_> = all
            .iter()
            .copied()
            .filter(|sv| !self.service_hidden(site, sv))
            .collect();
        (shown.len() != all.len()).then_some(shown)
    }

    pub fn load(db: &Db, default_root: &str) -> Result<Self> {
        let mut s: Settings = match db.get_setting(KEY)? {
            Some(json) => match serde_json::from_str(&json) {
                Ok(settings) => settings,
                Err(_) => {
                    // Do not log the parser error or settings contents:
                    // either can contain account or proxy credentials.
                    db.set_setting(RECOVERY_KEY, &json)?;
                    log::warn!("Some settings could not be read; kept the original and recovered valid fields");
                    recover_settings(&json)
                }
            },
            None => {
                let mut s = Settings::default();
                // Settings never saved but files already downloaded (with
                // the old default): keep their layout.
                let downloaded: i64 = db
                    .conn()?
                    .query_row("SELECT COUNT(*) FROM downloads", [], |r| r.get(0))
                    .unwrap_or(0);
                if downloaded > 0 {
                    s.creator_template = OLD_CREATOR_TEMPLATE.into();
                    s.save(db)?;
                }
                s
            }
        };
        if s.download_root.trim().is_empty() {
            s.download_root = default_root.to_string();
        }
        s.max_concurrent_downloads = s.max_concurrent_downloads.clamp(1, 16);
        s.check_interval_hours = s.check_interval_hours.clamp(1, 24 * 365);
        s.favorites_refresh_hours = s.favorites_refresh_hours.clamp(1, 168);
        s.hydrus.fill_legacy_client_ids();
        s.hydrus.normalize();
        s.hydrus.load_access_keys(db);
        s.update_backups_keep = s.update_backups_keep.clamp(1, 50);
        if s.update_channel != "stable" && s.update_channel != "testing" {
            s.update_channel = "stable".into();
        }
        s.load_booru_keys(db);
        s.proxy.restore_password(db);
        Ok(s)
    }

    pub(crate) fn without_hydrus_secrets(mut self) -> Self {
        for client in &mut self.hydrus.clients {
            client.has_access_key = !client.access_key.is_empty();
            client.access_key.clear();
            client.clear_access_key = false;
        }
        self
    }

    pub(crate) fn keep_legacy_hydrus_keys(&mut self, db: &Db) -> Result<()> {
        let mut legacy = db.get_setting(KEY)?.as_deref().map(recover_settings).unwrap_or_default().hydrus;
        legacy.fill_legacy_client_ids();
        for client in &mut self.hydrus.clients {
            client.access_key = legacy.clients.iter_mut()
                .find(|c| c.id == client.id && crate::hydrus::normalize_url(&c.url) == client.url)
                .map(|c| std::mem::take(&mut c.access_key)).unwrap_or_default();
            client.has_access_key = false;
            client.clear_access_key = false;
        }
        // Older binaries must not send a retained old key to a changed endpoint.
        // Keep detached legacy records for phase two, never read them at runtime.
        let detached: Vec<_> = legacy.clients.into_iter().filter(|c| !c.access_key.is_empty()).collect();
        if !detached.is_empty() {
            let key = "credential_vault.hydrus_legacy";
            let mut retained: Vec<serde_json::Value> = db.get_setting(key)?
                .as_deref().map(serde_json::from_str).transpose()?.unwrap_or_default();
            for c in detached {
                let record = serde_json::json!({"id": c.id, "url": c.url, "accessKey": c.access_key});
                if !retained.contains(&record) { retained.push(record); }
            }
            db.set_setting(key, &serde_json::to_string(&retained)?)?;
        }
        Ok(())
    }

    fn load_booru_keys(&mut self, db: &Db) {
        for (board, account) in &mut self.boorus.sites {
            let legacy = (!account.api_key.is_empty())
                .then(|| serde_json::to_string(&(&account.user, &account.api_key)).ok())
                .flatten();
            account.api_key = match crate::credential_vault::get(db, BOORU_KEY_SCOPE, board, legacy.as_deref()) {
                Ok(saved) => saved
                    .and_then(|entry| serde_json::from_str::<(String, String)>(&entry).ok())
                    .filter(|(user, _)| user == &account.user)
                    .map(|(_, key)| key)
                    .unwrap_or_default(),
                Err(_) => {
                    log::warn!("A Booru key could not be read from the system credential vault");
                    String::new()
                }
            };
        }
    }

    pub(crate) fn without_booru_secrets(mut self) -> Self {
        for account in self.boorus.sites.values_mut() {
            if !account.api_key.is_empty() {
                account.api_key = BOORU_KEY_SAVED.into();
            }
        }
        self
    }

    pub(crate) fn apply_booru_key_changes(&mut self, db: &Db, old: &Settings) -> Result<()> {
        // Resolve UI placeholders before any writes. A new username must not
        // inherit a key belonging to the preceding account on this board.
        for (board, account) in &mut self.boorus.sites {
            if account.api_key == BOORU_KEY_SAVED {
                let previous = old.boorus.sites.get(board)
                    .filter(|a| !a.api_key.is_empty() && a.user == account.user)
                    .ok_or_else(|| crate::error::Error::other("Enter the Booru key for the new username, or remove the saved key."))?;
                account.api_key.clone_from(&previous.api_key);
            }
        }
        for (board, account) in &self.boorus.sites {
            let previous = old.boorus.sites.get(board);
            let changed = previous.and_then(|a| (!a.api_key.is_empty()).then_some((&a.user, &a.api_key)))
                != (!account.api_key.is_empty()).then_some((&account.user, &account.api_key));
            if changed {
                let entry = (!account.api_key.is_empty())
                    .then(|| serde_json::to_string(&(&account.user, &account.api_key))).transpose()?;
                crate::credential_vault::set(db, BOORU_KEY_SCOPE, board, entry.as_deref())?;
            }
        }
        for (board, account) in &old.boorus.sites {
            if !account.api_key.is_empty() && !self.boorus.sites.contains_key(board) {
                crate::credential_vault::set(db, BOORU_KEY_SCOPE, board, None)?;
            }
        }
        Ok(())
    }

    fn keep_legacy_booru_keys(&mut self, db: &Db) -> Result<()> {
        // Phase one keeps only the legacy plaintext already in SQLite, so
        // a successful vault migration can be verified before cleanup.
        use sha2::{Digest, Sha256};

        for account in self.boorus.sites.values_mut() {
            account.api_key.clear();
        }
        let previous = db.get_setting(KEY)?.and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok());
        let Some(sites) = previous.as_ref()
            .and_then(|app| app.get("boorus")?.get("sites")?.as_object()) else { return Ok(()) };
        for (board, previous) in sites {
            let Some(key) = previous.get("apiKey").and_then(|key| key.as_str()).filter(|key| !key.is_empty()) else { continue };
            let user = previous.get("user").and_then(|user| user.as_str()).unwrap_or_default();
            if let Some(account) = self.boorus.sites.get_mut(board).filter(|account| account.user == user) {
                account.api_key = key.to_string();
            } else {
                // Keep the old credential for the later cleanup, but never
                // leave it under a new username in a rollback build's config.
                // This detached copy is excluded from backups and never read for auth.
                let identity = hex::encode(Sha256::digest(serde_json::to_vec(&(board, user))?));
                let name = format!("credential_vault.booru_legacy.{identity}");
                db.set_setting(&name, &serde_json::to_string(&(board, user, key))?)?;
            }
        }
        Ok(())
    }

    pub(crate) fn without_proxy_secrets(mut self) -> Self {
        self.proxy.password.clear();
        if self.proxy.host.contains('@') {
            self.proxy.host.clear();
        }
        self.proxy.clear_password = false;
        self
    }

    pub fn save(&self, db: &Db) -> Result<()> {
        let _write = LEGACY_SETTINGS_WRITE.lock().unwrap();
        crate::proxy::preserve_legacy_password(db, KEY)?;
        let mut stored = self.clone().without_proxy_secrets();
        stored.keep_legacy_hydrus_keys(db)?;
        stored.keep_legacy_booru_keys(db)?;
        db.set_setting(KEY, &serde_json::to_string(&stored)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sites::SiteId;

    #[test]
    fn booru_settings_keep_only_old_sqlite_values_and_hide_runtime_keys() {
        use sha2::Digest;

        const LEGACY: &str = "fixture_old_booru_key";
        const NEW: &str = "fixture_new_booru_key";
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("booru-credentials.db")).unwrap();
        db.set_setting(KEY, &serde_json::json!({
            "boorus": {"sites": {"danbooru": {"enabled": true, "user": "old-user", "apiKey": LEGACY}}}
        }).to_string()).unwrap();
        let mut settings = Settings::default();
        settings.boorus.sites.insert("danbooru".into(), crate::boorus::BooruAccount {
            user: "old-user".into(), api_key: NEW.into(), enabled: true, ..Default::default()
        });
        settings.boorus.sites.insert("e621".into(), crate::boorus::BooruAccount {
            user: "new-user".into(), api_key: NEW.into(), enabled: true, ..Default::default()
        });
        settings.save(&db).unwrap();
        let stored = db.get_setting(KEY).unwrap().unwrap();
        let persisted: Settings = serde_json::from_str(&stored).unwrap();
        assert!(!stored.contains(NEW));
        assert_eq!(persisted.boorus.sites["danbooru"].api_key, LEGACY);
        assert!(persisted.boorus.sites["e621"].api_key.is_empty());
        let masked = settings.clone().without_booru_secrets();
        assert_eq!(masked.boorus.sites["danbooru"].api_key, BOORU_KEY_SAVED);
        let mut mismatched = masked;
        mismatched.boorus.sites.get_mut("danbooru").unwrap().user = "another-user".into();
        assert!(mismatched.apply_booru_key_changes(&db, &settings).is_err());

        let mut edited = settings;
        edited.boorus.sites.get_mut("danbooru").unwrap().user = "another-user".into();
        edited.save(&db).unwrap();
        let stored = db.get_setting(KEY).unwrap().unwrap();
        assert!(!stored.contains(LEGACY) && !stored.contains(NEW));
        let identity = hex::encode(sha2::Sha256::digest(
            serde_json::to_vec(&("danbooru", "old-user")).unwrap()
        ));
        let detached = db.get_setting(&format!("credential_vault.booru_legacy.{identity}")).unwrap().unwrap();
        assert_eq!(serde_json::from_str::<(String, String, String)>(&detached).unwrap(),
            ("danbooru".into(), "old-user".into(), LEGACY.into()));
    }

    #[test]
    fn invalid_field_keeps_other_settings_and_preserves_raw_copy() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("settings.db")).unwrap();
        let original = r#"{"downloadRoot":"/my-library","postTemplate":"{title}/{date}",
            "maxConcurrentDownloads":"from-a-newer-build","updateChannel":"future",
            "proxy":{"mode":"none","host":"saved-proxy","port":"invalid"}}"#;
        db.set_setting(KEY, original).unwrap();
        let settings = Settings::load(&db, "/fallback").unwrap();
        assert_eq!(settings.download_root, "/my-library");
        assert_eq!(settings.post_template, "{title}/{date}");
        assert_eq!(
            settings.max_concurrent_downloads,
            Settings::default().max_concurrent_downloads
        );
        assert_eq!(settings.proxy.host, "saved-proxy");
        assert_eq!(settings.proxy.port, ProxySettings::default().port);
        assert_eq!(db.get_setting(KEY).unwrap().as_deref(), Some(original));
        assert_eq!(
            db.get_setting(RECOVERY_KEY).unwrap().as_deref(),
            Some(original)
        );

        settings.save(&db).unwrap();
        assert_ne!(db.get_setting(KEY).unwrap().as_deref(), Some(original));
        assert_eq!(
            db.get_setting(RECOVERY_KEY).unwrap().as_deref(),
            Some(original)
        );
    }

    #[test]
    fn hydrus_settings_keep_only_the_previous_sqlite_keys_during_phase_one() {
        const OLD: &str = "dummy_legacy_hydrus_key";
        const REPLACEMENT: &str = "dummy_replacement_hydrus_key";
        const NEW: &str = "dummy_new_hydrus_key";
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("settings.db")).unwrap();
        let json = serde_json::json!({"hydrus": {"clients": [{"accessKey": OLD}]}});
        db.set_setting(KEY, &json.to_string()).unwrap();
        let mut s = recover_settings(&json.to_string());
        s.hydrus.fill_legacy_client_ids();
        s.hydrus.clients[0].access_key = REPLACEMENT.into();
        s.hydrus.clients.push(crate::hydrus::HydrusClient {
            id: "new".into(), access_key: NEW.into(), ..Default::default()
        });

        s.save(&db).unwrap();
        let saved = db.get_setting(KEY).unwrap().unwrap();
        let legacy: Settings = serde_json::from_str(&saved).unwrap();
        assert_eq!(legacy.hydrus.clients[0].id, "legacy-hydrus-0");
        assert_eq!(legacy.hydrus.clients[0].access_key, OLD);
        assert!(legacy.hydrus.clients[1].access_key.is_empty());
        assert!(!saved.contains(REPLACEMENT));
        assert!(!saved.contains(NEW));

        let public = s.without_hydrus_secrets();
        assert!(public.hydrus.clients.iter().all(|c| c.has_access_key && c.access_key.is_empty()));
        let encoded = serde_json::to_string(&public).unwrap();
        assert!(!encoded.contains(REPLACEMENT));
        assert!(!encoded.contains(NEW));
    }

    #[test]
    fn hydrus_key_migrates_replaces_and_clears_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.db");
        let legacy = serde_json::json!({"hydrus": {"clients": [{"id": "fixed-dev", "accessKey": "test_old_key"}]}}).to_string();
        let db = Db::open(&file).unwrap();
        db.set_setting(KEY, &legacy).unwrap();
        let current = Settings::load(&db, "/fallback").unwrap();
        assert_eq!(current.hydrus.clients[0].access_key, "test_old_key");
        assert_eq!(db.get_setting(KEY).unwrap().as_deref(), Some(legacy.as_str()));

        let mut editing = current.clone().without_hydrus_secrets();
        editing.hydrus.clients[0].access_key = "test_new_key".into();
        editing.hydrus.apply_access_key_edits(&db, &current.hydrus).unwrap();
        editing.save(&db).unwrap();
        drop(db);

        let db = Db::open(&file).unwrap();
        let current = Settings::load(&db, "/fallback").unwrap();
        assert_eq!(current.hydrus.clients[0].access_key, "test_new_key");
        let mut editing = current.clone().without_hydrus_secrets();
        editing.hydrus.apply_access_key_edits(&db, &current.hydrus).unwrap();
        assert_eq!(editing.hydrus.clients[0].access_key, "test_new_key");
        editing.hydrus.clients[0].clear_access_key = true;
        editing.hydrus.apply_access_key_edits(&db, &current.hydrus).unwrap();
        editing.save(&db).unwrap();
        drop(db);

        let db = Db::open(&file).unwrap();
        let current = Settings::load(&db, "/fallback").unwrap();
        assert!(current.hydrus.clients[0].access_key.is_empty());
        let stored: Settings = serde_json::from_str(&db.get_setting(KEY).unwrap().unwrap()).unwrap();
        assert_eq!(stored.hydrus.clients[0].access_key, "test_old_key");
    }

    #[test]
    fn site_order() {
        let s = Settings {
            site_order: vec!["pawchive".into(), "cumst".into()],
            ..Default::default()
        };
        assert_eq!(
            s.ordered_sites(),
            vec![
                SiteId::Pawchive,
                SiteId::Cumst,
                SiteId::Kemono,
                SiteId::Coomer
            ]
        );
        assert_eq!(Settings::default().ordered_sites(), SiteId::ALL.to_vec());
    }

    #[test]
    fn site_limits() {
        let mut s = Settings::default();
        assert_eq!(s.limits(SiteId::Pawchive).max_files, 1);
        assert_eq!(s.limits(SiteId::Kemono).file_gap_ms, 0);
        s.site_limits.insert(
            "kemono".into(),
            SiteLimits {
                max_files: 0,
                file_gap_ms: 2000,
                api_gap_ms: 0,
            },
        );
        let k = s.limits(SiteId::Kemono);
        assert_eq!((k.max_files, k.file_gap_ms, k.api_gap_ms), (1, 2000, 50));
    }
}

fn default_post_cache_mb() -> u64 {
    10 * 1024
}

fn default_post_recheck_days() -> u64 {
    7
}

fn yes() -> bool {
    true
}
