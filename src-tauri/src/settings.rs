use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::error::Result;

const KEY: &str = "app";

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
    pub max_concurrent_downloads: usize,
    pub paused: bool,
    /// How often followed creators are checked for new posts.
    pub sync_interval_minutes: u64,
    pub sync_on_startup: bool,
    /// Minimum gap between API calls to one site, in milliseconds.
    pub api_min_interval_ms: u64,
    /// Thumbnail disk cache cap.
    pub thumb_cache_mb: u64,
    /// Domain overrides, e.g. {"kemono": "https://kemono.cr"}. These sites move
    /// domains every so often, so this is user-editable.
    pub base_urls: HashMap<String, String>,
    /// Look for a new release on startup.
    pub auto_check_updates: bool,
    /// Sites switched off: hidden from the app, followed creators not checked.
    pub disabled_sites: Vec<String>,
    /// "site:service" pairs hidden from search and feeds (e.g. "kemono:discord").
    pub hidden_services: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            download_root: String::new(),
            creator_template: "{site}/{service}/{creator}".into(),
            post_template: "{date} {title} [{post_id}]".into(),
            file_template: "{index} {filename}".into(),
            write_metadata: true,
            max_concurrent_downloads: 3,
            paused: false,
            sync_interval_minutes: 60,
            sync_on_startup: true,
            api_min_interval_ms: 350,
            thumb_cache_mb: 2048,
            base_urls: HashMap::new(),
            auto_check_updates: true,
            disabled_sites: Vec::new(),
            hidden_services: Vec::new(),
        }
    }
}

impl Settings {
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
        let shown: Vec<_> = all.iter().copied().filter(|sv| !self.service_hidden(site, sv)).collect();
        (shown.len() != all.len()).then_some(shown)
    }

    pub fn load(db: &Db, default_root: &str) -> Result<Self> {
        let mut s: Settings = match db.get_setting(KEY)? {
            Some(json) => serde_json::from_str(&json).unwrap_or_default(),
            None => Settings::default(),
        };
        if s.download_root.trim().is_empty() {
            s.download_root = default_root.to_string();
        }
        s.max_concurrent_downloads = s.max_concurrent_downloads.clamp(1, 16);
        s.sync_interval_minutes = s.sync_interval_minutes.max(5);
        Ok(s)
    }

    pub fn save(&self, db: &Db) -> Result<()> {
        db.set_setting(KEY, &serde_json::to_string(self)?)
    }
}
