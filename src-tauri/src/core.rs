//! Application core: everything the UI commands, the download workers and the
//! sync scheduler share.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use r2d2_sqlite::rusqlite::{params, params_from_iter, OptionalExtension, Row};
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::Notify;

use crate::db::{json_col, now, Db};
use crate::error::{Error, Result};
use crate::http::Http;
use crate::paths;
use crate::settings::Settings;
use crate::sites::{
    is_dm_id, kemono, onlyhaven, Creator, CreatorQuery, Family, MediaFile, MediaKind, Page, Post,
    PostQuery, SiteId, SiteInfo, TagCount, DM_PREFIX,
};
use crate::storage::{self, Dirs};

/// Tauri runtime; tests swap in the mock runtime.
#[cfg(not(test))]
pub type Rt = tauri::Wry;
#[cfg(test)]
pub type Rt = tauri::test::MockRuntime;

/// The Kemono creator list is refreshed when older than this.
const INDEX_MAX_AGE: i64 = 24 * 3600;
/// A finished page-by-page creator list (cum.st) catches up this often.
const PAGED_CATCH_UP_EVERY: i64 = 3600;
/// A first pass that stopped (app closed, network down) resumes after this.
const PAGED_RETRY_AFTER: i64 = 15 * 60;
/// Catch-up pages read at the quicker pace before slowing down.
const PAGED_FAST_PAGES: u32 = 20;

/// Uneven waits between the pages of a creator list: no fixed rhythm.
struct Pace(u64);

impl Pace {
    fn new() -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Pace(seed | 1)
    }

    /// A number in `lo..hi` (xorshift; nothing here needs to be secure).
    fn between(&mut self, lo: u64, hi: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        lo + self.0 % (hi - lo).max(1)
    }

    /// First pass: 3 to 9 seconds a page, now and then a longer break (about
    /// 7.5 seconds on average: some two hours for 50,000 creators).
    async fn slow(&mut self) {
        let mut ms = self.between(3_000, 9_000);
        if self.between(0, 25) == 0 {
            ms += self.between(20_000, 60_000);
        }
        Self::wait(ms).await;
    }

    /// Catching up: half a second to 2.5 seconds a page.
    async fn fast(&mut self) {
        let ms = self.between(500, 2_500);
        Self::wait(ms).await;
    }

    async fn wait(ms: u64) {
        // Tests run the same pages a thousand times faster.
        let ms = if cfg!(test) { ms / 1000 } else { ms };
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}

/// Sites whose creator "updated" time moves whenever posts are added
/// (Kemono, Coomer, Pawchive: it is the last import), so an unchanged one
/// means the stored post list is still complete.
fn trusts_updated(site: SiteId) -> bool {
    site.family() == Family::Kemono
}
/// How long "Download all" trusts a creator's stored post list before
/// reading it in full again, to catch edits to older posts that the
/// creator's "updated" time doesn't always show.
const FULL_RESYNC_SECS: i64 = 7 * 24 * 3600;
/// How long opening a post waits for the files it links to (MEGA, Drive...).
const EXTRAS_TIME_LIMIT: Duration = Duration::from_secs(25);
/// Stored for a link whose host didn't answer in time.
const SLOW_HOST: &str = "the file host didn't answer in time";

#[derive(Default)]
pub(crate) struct ExternalAttachments {
    pub(crate) missing: usize,
    pub(crate) unavailable: bool,
    files: Vec<crate::external::ExtFile>,
}

pub struct Core {
    pub app: AppHandle<Rt>,
    pub db: Db,
    pub http: Arc<Http>,
    pub settings: RwLock<Settings>,
    pub thumbs_dir: PathBuf,
    pub dirs: Dirs,
    /// Download ids currently running -> cancel flag.
    pub active: Mutex<HashMap<i64, Arc<AtomicBool>>>,
    /// Serialize verified file promotion through the library record, not network transfer.
    pub(crate) content_commit: tokio::sync::Mutex<()>,
    /// Sources the user paused for this session, independent of rate holds.
    pub paused_download_sources: Mutex<HashSet<String>>,
    /// Per-site download slots: (files running, earliest next start).
    pub site_slots: Mutex<HashMap<String, (usize, std::time::Instant)>>,
    /// Kept group stats (My creators), by service and members.
    group_stats_kept: Mutex<GroupStatsCache>,
    pub dl_wake: Notify,
    pub sync_wake: Notify,
    /// Base URL of the local playback server (set once at startup).
    pub media_base: std::sync::OnceLock<Vec<String>>,
    index_busy: Mutex<HashSet<SiteId>>,
    creator_jobs: Mutex<HashSet<String>>,
    blacklist: RwLock<HashSet<(SiteId, String, String)>>,
    pub update_gate: crate::updates::UpdateGate,
    /// Download speed limit shared by all downloads.
    pub throttle: crate::throttle::Throttle,
    /// Download sources on hold (quota, rate limits) and a full drive.
    pub holds: crate::sources::Holds,
    /// Load sharing between sites: file server health, posts to look up.
    pub mirrors: crate::mirrors::Mirrors,
    /// Hydrus clients' statuses.
    pub hydrus: crate::hydrus::Hydrus,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlacklistEntry {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub name: String,
    pub added_at: i64,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Subscription {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub name: String,
    pub enabled: bool,
    pub auto_download: bool,
    pub created_at: i64,
    pub last_checked: i64,
    pub last_new_at: i64,
    pub last_new_count: i64,
    pub last_error: Option<String>,
    pub avatar_url: Option<String>,
    pub avatar_thumbhash: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountInfo {
    pub site: SiteId,
    pub username: Option<String>,
    pub logged_in_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostAccountInfo {
    pub host: String,
    pub label: String,
    /// Logs in with an API key instead of an email and password.
    pub api_key: bool,
    pub username: Option<String>,
    pub logged_in_at: Option<i64>,
    pub quota: Option<crate::external::HostQuota>,
    pub quota_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexStatus {
    pub site: SiteId,
    pub creators: i64,
    pub refreshed_at: i64,
    pub refreshing: bool,
    /// Whether the list has everyone (cum.st's is loaded page by page).
    pub complete: bool,
    /// How many creators with content the site lists, when it says (cum.st).
    pub total: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PostDownloadState {
    pub post_id: String,
    /// Files in the post.
    pub total: i64,
    /// Files fully downloaded and still on disk.
    pub done: i64,
    /// Files waiting or downloading in the queue.
    pub queued: i64,
    /// Files whose download failed.
    pub failed: i64,
    /// Of `done`, files that are only a lower-quality stand-in.
    pub lowq: i64,
    /// "complete" | "lowq" (all there, some lower quality) | "partial" | "queued" | "none"
    pub state: &'static str,
    /// Set when the state is the same post's on another site (nothing of it
    /// downloaded or queued on this one).
    pub via: Option<SiteId>,
    /// Library id of the post's first video on disk (played on the post's
    /// card when "Play videos on cards" is on).
    pub cover_video: Option<i64>,
}

/// Stats for a followed creator, from the cached post list and the library.
#[derive(Debug, Clone, Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct CreatorStats {
    pub site: String,
    pub service: String,
    pub creator_id: String,
    /// Posts the site says the creator has (if it says).
    pub post_count: Option<i64>,
    /// Posts in the local cache (stats are based on these).
    pub posts_known: i64,
    /// Newest post date (unix), 0 if unknown.
    pub latest_post: i64,
    pub images: i64,
    pub videos: i64,
    pub other_files: i64,
    pub total_files: i64,
    /// Sum of file sizes the site reported.
    pub total_bytes: i64,
    /// How many files had a size (Kemono-family sites don't give sizes).
    pub sized_files: i64,
    pub posts_with_files: i64,
    pub complete_posts: i64,
    pub partial_posts: i64,
    /// Bytes on disk for this creator's downloaded files.
    pub disk_bytes: i64,
    pub files_on_disk: i64,
    /// Files only on disk as a lower-quality stand-in.
    pub lowq_files: i64,
    /// Still being worked out (My creators fills it in when done): only
    /// the post count and what's on disk are set.
    pub pending: bool,
}

/// A creator with downloaded files (Library page).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryCreator {
    pub creator: Creator,
    pub posts: i64,
    pub files: i64,
    pub bytes: i64,
    pub lowq_files: i64,
    pub last_download: i64,
    pub followed: bool,
}

/// A post's files as (kind, size), for creator stats.
type PostFileKinds = Vec<(Option<String>, Option<i64>)>;

/// A row of the "My creators" page: followed and/or downloaded creators.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedCreator {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub name: String,
    pub avatar_url: Option<String>,
    pub avatar_thumbhash: Option<String>,
    /// Present when followed (on this site; see `subscriptions`).
    pub subscription: Option<Subscription>,
    /// Stats over all of `sites` (a shared post counts once).
    pub stats: CreatorStats,
    /// The same creator on every site that has them (matched by the
    /// platform's own ID), this row's own site first.
    pub sites: Vec<CreatorSite>,
    /// Follows of this creator on any of `sites`.
    pub subscriptions: Vec<Subscription>,
    /// The creator's linked accounts' group (`account_groups.grp`): rows
    /// with the same group are one person.
    pub account_group: Option<String>,
    /// The boorus with a search for the creator, with their progress.
    pub boorus: Vec<crate::boorus::CreatorBooru>,
    /// Followed on the boorus ("Booru" under Follow).
    pub booru_followed: bool,
}

/// One site's copy of a creator in a merged "My creators" row.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatorSite {
    pub site: SiteId,
    pub creator_id: String,
    pub followed: bool,
    /// In the user's favorites on that site.
    pub favorited: bool,
}

/// A creator favorited on a site (My creators > Site favorites).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FavoriteCreator {
    pub creator: Creator,
    pub followed: bool,
    /// When StashDDL first saw it in the favorites (the earliest of the
    /// merged sites'). The sites don't say when something was favorited.
    pub favorited_at: i64,
    /// Its place in the site's own favorites list (0 first).
    pub position: i64,
    /// In the merged list: the same creator on every site that has them
    /// (favorited there or matched by the platform's own ID), this one first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sites: Vec<CreatorSite>,
}

/// Per-site state of favorites reading.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FavoritesStatus {
    pub site: SiteId,
    pub logged_in: bool,
    pub refreshed_at: i64,
    pub creators: i64,
    pub posts: i64,
    pub error: Option<String>,
}

/// A downloaded post with its download state (Library page).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryPost {
    pub post: Post,
    pub state: Option<PostDownloadState>,
    pub last_download: i64,
    /// Size of the post's files on disk.
    pub bytes: i64,
    /// A booru download (its file, booru post and any site post with the
    /// same file).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub booru: Option<crate::boorus::BooruCard>,
}

/// Counts a change to a creator's stored posts (`posts_gen`), so kept
/// stats know to be worked out again.
fn posts_changed(conn: &r2d2_sqlite::rusqlite::Connection, site: &str, service: &str, creator_id: &str) -> r2d2_sqlite::rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO posts_gen (site, service, creator_id, gen) VALUES (?1, ?2, ?3, 1)
         ON CONFLICT DO UPDATE SET gen = gen + 1",
    )?
    .execute(params![site, service, creator_id])?;
    Ok(())
}

/// A group's members as saved in `group_stats`.
fn group_members_key(members: &[(SiteId, String)]) -> String {
    serde_json::to_string(&members.iter().map(|(s, id)| (s.as_str(), id.as_str())).collect::<Vec<_>>()).unwrap_or_default()
}

/// A member's state for kept group stats: its posts change count and
/// stored posts, its downloaded files (count, newest id, newest download,
/// missing, bytes), its library posts (count, files, newest) and its creator
/// record (post count, updated).
type MemberSig = (i64, i64, [i64; 5], [i64; 3], Option<(Option<i64>, i64)>);
type GroupStatsCache = HashMap<(String, Vec<(SiteId, String)>), (Vec<MemberSig>, CreatorStats)>;

/// The Downloaded page's last sorted list: (query, library version, when,
/// posts).
type LibraryCand = (SiteId, String, String, String, i64, Option<String>, Option<String>, PostDownloadState);
static LIBRARY_PAGES: parking_lot::Mutex<Vec<(String, String, i64, Vec<LibraryCand>)>> =
    parking_lot::Mutex::new(Vec::new());
/// The same for an order or filter that needs every post in full.
static LIBRARY_FULL: parking_lot::Mutex<Vec<(String, (i64, i64, i64, i64), i64, Vec<LibraryPost>)>> =
    parking_lot::Mutex::new(Vec::new());

/// A Downloaded list entry as saved in `library_lists`.
#[derive(Serialize, serde::Deserialize)]
struct SavedCand(SiteId, String, String, String, i64, Option<String>, Option<String>, SavedState);
#[derive(Serialize, serde::Deserialize)]
struct SavedState(String, i64, i64, i64, i64, i64, String, Option<SiteId>, Option<i64>);

impl From<&LibraryCand> for SavedCand {
    fn from(c: &LibraryCand) -> Self {
        let s = &c.7;
        SavedCand(
            c.0,
            c.1.clone(),
            c.2.clone(),
            c.3.clone(),
            c.4,
            c.5.clone(),
            c.6.clone(),
            SavedState(s.post_id.clone(), s.total, s.done, s.queued, s.failed, s.lowq, s.state.into(), s.via, s.cover_video),
        )
    }
}

impl From<SavedCand> for LibraryCand {
    fn from(c: SavedCand) -> Self {
        let s = c.7;
        let state = match s.6.as_str() {
            "complete" => "complete",
            "lowq" => "lowq",
            "partial" => "partial",
            "queued" => "queued",
            _ => "none",
        };
        (
            c.0,
            c.1,
            c.2,
            c.3,
            c.4,
            c.5,
            c.6,
            PostDownloadState {
                post_id: s.0,
                total: s.1,
                done: s.2,
                queued: s.3,
                failed: s.4,
                lowq: s.5,
                state,
                via: s.7,
                cover_video: s.8,
            },
        )
    }
}

/// Keeps `entry` as the newest of at most `max` lists (one per query).
fn keep_library_list<V, T>(list: &mut Vec<(String, V, i64, T)>, entry: (String, V, i64, T), max: usize) {
    list.retain(|c| c.0 != entry.0);
    list.push(entry);
    if list.len() > max {
        list.remove(0);
    }
}

/// Filters and order for Downloaded → Posts and Boorus.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LibraryQuery {
    pub site: Option<String>,
    /// Every word must appear in the title, text, tags, creator name or ID.
    pub q: String,
    /// Creators as "site:service:creator_id": only these (when any) ...
    pub include: Vec<String>,
    /// ... and never these.
    pub exclude: Vec<String>,
    /// Saved file kinds. In Boorus, "gif" is separate from "image".
    pub kinds: Vec<String>,
    /// "" | "complete" (all files there, also lower-quality stand-ins) | "partial"
    pub state: String,
    /// "" | "in" (a file of the post is in Hydrus) | "out" (none is)
    pub hydrus: String,
    /// Files on disk.
    pub min_files: Option<i64>,
    pub max_files: Option<i64>,
    /// "downloaded" | "published" | "size" | "files" | "duration"
    pub sort: String,
    pub asc: bool,
    /// "" (all) | "no" (site posts only) | "only" (booru downloads only).
    pub boorus: String,
}

/// A finished download that still exists on disk, playable via `media://`.
/// Per-creator choices.
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatorPrefs {
    /// Leave out GIFs uploaded to the site in posts that have a video (some
    /// animators add a small low-framerate preview of each one).
    pub skip_preview_gifs: bool,
    /// Leave out RedGifs videos in posts that also have a video elsewhere
    /// (MEGA, Drive, the site...): creators who post RedGifs as a
    /// lower-quality watch link next to the real download. Downloaded after
    /// all when one of the post's other videos fails for good.
    #[serde(default)]
    pub skip_redgifs_copies: bool,
}

/// Has `url` of the post failed for good, with no other copy of the same
/// name (on another host) left that hasn't?
fn twin_lost(post: &Post, url: &str, failed: &[String]) -> bool {
    if !failed.iter().any(|f| f == url) {
        return false;
    }
    let Some(name) = post.files.iter().find(|f| f.url == url).map(|f| f.name.to_lowercase()) else {
        return true;
    };
    if post
        .files
        .iter()
        .any(|f| f.url != url && f.name.to_lowercase() == name && !failed.contains(&f.url))
    {
        return false;
    }
    // The same link text: "(White)" on MEGA failed, "(White)" on RedGifs
    // is still there (its name is made up, so only the text says so).
    let texts = crate::external::link_texts(post.html.as_deref().unwrap_or(""), true);
    let Some(text) = texts.get(url).map(|t| t.to_lowercase()) else {
        return true;
    };
    !post.files.iter().any(|f| {
        f.url != url
            && !failed.contains(&f.url)
            && texts.get(&f.url).is_some_and(|t| t.to_lowercase() == text)
    })
}

/// The start of why a preview GIF of a post was skipped.
pub const PREVIEW_GIF: &str = "Preview GIF";

/// The quality of a preview GIF downloaded because its video failed.
pub const GIF_STAND_IN: &str = "GIF";

/// Why a RedGifs file of a post was skipped.
pub const SMALLER_COPY: &str = "Smaller copy";
pub const REDGIFS_COPY: &str =
    "RedGifs copy: this post has the video elsewhere (downloaded if that copy fails)";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalFile {
    /// Library id (used by the local media server).
    pub id: i64,
    /// Remote URL of the file (matches `MediaFile.url`).
    pub url: String,
    pub name: String,
    pub dest: String,
    pub size: Option<i64>,
    pub sha256: Option<String>,
    /// None = original quality; else e.g. "720p" (a lower-quality stand-in).
    pub quality: Option<String>,
    /// For lower-quality files: the original file's URL.
    pub original_url: Option<String>,
    /// For an archive: the folder it was extracted into. Equal to `dest`
    /// when the archive itself was deleted afterwards.
    pub extracted_to: Option<String>,
    /// Set for a file from an earlier version of the post (revision id).
    pub revision: Option<String>,
    /// A Hydrus client has the file.
    pub in_hydrus: bool,
    /// StashDDL's copy is gone: `dest` is Hydrus's copy (or the file can't
    /// be reached right now).
    pub hydrus_only: bool,
    /// What sending it to Hydrus ran into or left out (an archive that
    /// needs a password, one kept for its other files…).
    pub hydrus_note: Option<String>,
    /// Only Hydrus has it and it can't be read right now (its storage
    /// can't be reached, no client that has it is online).
    pub unreachable: bool,
    /// Downloaded through the same post on another site.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<SiteId>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct JobEvent<'a> {
    kind: &'a str,
    key: String,
    message: String,
    done: bool,
}

pub(crate) const CREATOR_COLS: &str =
    "c.site, c.service, c.id, c.name, c.display_name, c.indexed, c.updated, c.favorited, c.post_count, c.avatar_thumbhash";

impl Core {
    /// The download folder as an absolute path.
    pub fn download_root(&self) -> std::path::PathBuf {
        storage::absolute_root(&self.dirs, &self.settings().download_root)
    }

    pub fn new(
        app: AppHandle<Rt>,
        db: Db,
        http: Arc<Http>,
        settings: Settings,
        dirs: Dirs,
    ) -> Self {
        http.apply_settings(&settings);
        let throttle = crate::throttle::Throttle::default();
        throttle.set_rate(settings.speed_limit_bytes());
        Core {
            app,
            db,
            http,
            settings: RwLock::new(settings),
            thumbs_dir: dirs.thumbs.clone(),
            dirs,
            active: Mutex::new(HashMap::new()),
            content_commit: tokio::sync::Mutex::new(()),
            paused_download_sources: Mutex::new(HashSet::new()),
            site_slots: Mutex::new(HashMap::new()),
            group_stats_kept: Mutex::new(HashMap::new()),
            dl_wake: Notify::new(),
            sync_wake: Notify::new(),
            media_base: std::sync::OnceLock::new(),
            index_busy: Mutex::new(HashSet::new()),
            creator_jobs: Mutex::new(HashSet::new()),
            blacklist: RwLock::new(HashSet::new()),
            update_gate: Default::default(),
            throttle,
            holds: Default::default(),
            mirrors: Default::default(),
            hydrus: Default::default(),
        }
    }

    // ---- blacklist ------------------------------------------------------------------

    pub fn load_blacklist(&self) -> Result<()> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare("SELECT site, service, creator_id FROM blacklist")?;
        let mut set = HashSet::new();
        for row in st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (site, service, id) = row?;
            if let Ok(site) = SiteId::parse(&site) {
                set.insert((site, service, id));
            }
        }
        *self.blacklist.write() = set;
        Ok(())
    }

    pub fn is_blacklisted(&self, site: SiteId, service: &str, id: &str) -> bool {
        self.blacklist
            .read()
            .contains(&(site, service.to_string(), id.to_string()))
    }

    /// Hide a creator everywhere. Also unfollows them; files on disk are kept.
    pub async fn blacklist_add(&self, site: SiteId, service: &str, id: &str) -> Result<()> {
        let name = match self.local_creator(site, service, id)? {
            Some(c) => c.display_name.unwrap_or(c.name),
            None => self.creator_name(site, service, id).await,
        };
        let conn = self.db.conn()?;
        conn.execute(
            "INSERT OR REPLACE INTO blacklist (site, service, creator_id, name, added_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![site.as_str(), service, id, name, now()],
        )?;
        conn.execute(
            "DELETE FROM subscriptions WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
            params![site.as_str(), service, id],
        )?;
        self.blacklist
            .write()
            .insert((site, service.to_string(), id.to_string()));
        let _ = self.app.emit("blacklist-changed", ());
        let _ = self.app.emit("subscriptions-changed", ());
        Ok(())
    }

    pub fn blacklist_remove(&self, site: SiteId, service: &str, id: &str) -> Result<()> {
        self.db.conn()?.execute(
            "DELETE FROM blacklist WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
            params![site.as_str(), service, id],
        )?;
        self.blacklist
            .write()
            .remove(&(site, service.to_string(), id.to_string()));
        let _ = self.app.emit("blacklist-changed", ());
        Ok(())
    }

    pub fn blacklist_list(&self) -> Result<Vec<BlacklistEntry>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare(
            "SELECT site, service, creator_id, name, added_at FROM blacklist ORDER BY added_at DESC",
        )?;
        let rows = st.query_map([], |r| {
            let site = SiteId::parse(&r.get::<_, String>(0)?).unwrap_or(SiteId::Kemono);
            let service: String = r.get(1)?;
            let creator_id: String = r.get(2)?;
            Ok(BlacklistEntry {
                avatar_url: self.creator_images(site, &service, &creator_id).0,
                site,
                service,
                creator_id,
                name: r.get(3)?,
                added_at: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    // ---- creator folders ----------------------------------------------------------------

    /// The creator's download folder, if anything of theirs has been downloaded
    /// and the folder still exists.
    pub fn creator_folder(&self, site: SiteId, service: &str, id: &str) -> Result<Option<PathBuf>> {
        // The library knows what is on disk even after the queue was cleared.
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT dest FROM library_files WHERE site = ?1 AND service = ?2 AND creator_id = ?3
               AND missing_at IS NULL
             ORDER BY completed_at DESC LIMIT 1",
        )?;
        let dest: Option<String> = st
            .query_row(params![site.as_str(), service, id], |r| r.get(0))
            .optional()?;
        let Some(dest) = dest else { return Ok(None) };
        let name: String = conn
            .query_row(
                "SELECT creator_name FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3 LIMIT 1",
                params![site.as_str(), service, id],
                |r| r.get(0),
            )
            .optional()?
            .or(self.local_creator_on(&conn, site, service, id)?.map(|c| c.name))
            .unwrap_or_else(|| id.to_string());
        let mut s = self.settings();
        s.download_root = storage::absolute_root(&self.dirs, &s.download_root)
            .to_string_lossy()
            .into_owned();
        let dir = paths::creator_dir(&s, site.as_str(), service, id, &name);
        if dir.is_dir() {
            return Ok(Some(dir));
        }
        // Templates changed since the download: fall back to the file's folders.
        let file = PathBuf::from(dest);
        let up = if s.post_template.trim().is_empty() {
            1
        } else {
            2
        };
        Ok(file
            .ancestors()
            .nth(up)
            .filter(|p| p.is_dir())
            .map(PathBuf::from))
    }

    /// All sites in the user's chosen order (Settings → sites): which copy
    /// of a creator or post comes first, and the fallbacks after it.
    pub fn site_order(&self) -> Vec<SiteId> {
        self.settings().ordered_sites()
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().clone()
    }

    pub fn update_settings(&self, mut s: Settings) -> Result<Settings> {
        let old_proxy = self.settings().proxy;
        s.proxy.prepare_password(&old_proxy)?;
        // A proxy setting that can't be used isn't saved.
        if s.proxy != old_proxy {
            crate::proxy::apply(reqwest::Client::builder(), &s.proxy)?.build()?;
        }
        s.hydrus.normalize();
        if s.update_channel != "stable" && s.update_channel != "testing" {
            s.update_channel = self.settings().update_channel;
        }
        s.update_backups_keep = s.update_backups_keep.clamp(1, 50);
        s.boorus.booru_org = {
            let mut names: Vec<String> = Vec::new();
            for n in s.boorus.booru_org.iter().filter_map(|n| crate::boorus::board_name(n)) {
                if !names.contains(&n) {
                    names.push(n);
                }
            }
            names
        };
        crate::boorus::register_boards(&s.boorus.booru_org);
        let old_hydrus = self.settings().hydrus;
        s.hydrus.apply_access_key_edits(&self.db, &old_hydrus)?;
        let hydrus_changed = s.hydrus != old_hydrus;
        s.download_root = storage::portable_relative(&self.dirs, s.download_root.trim());
        if s.download_root.is_empty() {
            s.download_root = storage::default_download_root(&self.dirs);
        }
        s.apply_booru_key_changes(&self.db, &self.settings())?;
        s.proxy.persist_password(&self.db, &old_proxy)?;
        s.save(&self.db)?;
        let sources_changed = self.settings().disabled_sources != s.disabled_sources;
        self.http.apply_settings(&s);
        self.throttle.set_rate(s.speed_limit_bytes());
        *self.settings.write() = s.clone();
        if sources_changed {
            if let Err(e) = self.note_disabled_sources(&s.disabled_sources) {
                log::warn!("could not mark downloads of switched-off sources: {e}");
            }
        }
        if hydrus_changed {
            self.hydrus.recheck();
            crate::hydrus_push::targets_changed(self);
            crate::hydrus_push::tag_rules_changed(self, &old_hydrus, &s.hydrus);
        }
        self.dl_wake.notify_one();
        self.sync_wake.notify_one();
        Ok(s)
    }

    /// Queued files of switched-off sources stay queued (they start once the
    /// source is on again); say why they wait.
    fn note_disabled_sources(&self, off: &[String]) -> Result<()> {
        let conn = self.db.conn()?;
        let rows: Vec<(i64, String, String, Option<String>)> = conn
            .prepare("SELECT id, url, site, error FROM downloads WHERE status = 'queued'")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let note = format!("Waiting: {}.", crate::sources::SOURCE_OFF);
        for (id, url, site, error) in rows {
            let is_off = off.contains(&crate::sources::source_of(&url, &site));
            let noted = error.as_deref() == Some(note.as_str());
            if is_off && !noted {
                conn.execute(
                    "UPDATE downloads SET error = ?2 WHERE id = ?1",
                    params![id, note],
                )?;
            } else if !is_off && noted {
                conn.execute("UPDATE downloads SET error = NULL WHERE id = ?1", [id])?;
            }
        }
        let _ = self.app.emit("download-status", -1);
        Ok(())
    }

    pub fn emit_job(&self, kind: &str, key: String, message: String, done: bool) {
        crate::activity::keyed(kind, &key, &message, done);
        let _ = self.app.emit(
            "job",
            JobEvent {
                kind,
                key,
                message,
                done,
            },
        );
    }

    pub fn site_infos(&self) -> Vec<SiteInfo> {
        let settings = self.settings();
        settings
            .ordered_sites()
            .iter()
            .map(|s| SiteInfo {
                enabled: settings.site_enabled(*s),
                hidden_services: s
                    .services()
                    .iter()
                    .filter(|sv| settings.service_hidden(*s, sv))
                    .map(|sv| sv.to_string())
                    .collect(),
                id: *s,
                label: s.label().to_string(),
                base_url: self.http.base(*s),
                services: s.services().iter().map(|x| x.to_string()).collect(),
                has_creator_index: s.has_creator_index(),
                supports_favorites: s.family() == Family::Kemono && s.supports_login(),
                supports_login: s.supports_login(),
                has_dms: s.has_dms(),
                default_limits: crate::settings::SiteLimits::default_for(*s),
                has_post_search: s.has_post_search(),
                has_tag_feed: s.has_tag_feed(),
            })
            .collect()
    }

    pub fn post_url(&self, site: SiteId, service: &str, creator_id: &str, post_id: &str) -> String {
        if let Some(uuid) = post_id.strip_prefix(DM_PREFIX) {
            return format!(
                "{}/creators/{}/{}/dm/{}",
                self.http.base(site),
                service,
                creator_id,
                uuid
            );
        }
        // cum.st has its own scheme: /creators/{service}/{id}/post/{post}.
        if site == SiteId::Cumst {
            return format!(
                "{}/creators/{}/{}/post/{}",
                self.http.base(site),
                service,
                creator_id,
                post_id
            );
        }
        format!(
            "{}/{}/user/{}/post/{}",
            self.http.base(site),
            service,
            creator_id,
            post_id
        )
    }

    // ---- creators -----------------------------------------------------------

    /// Avatar and banner URLs for a creator.
    fn creator_images(
        &self,
        site: SiteId,
        service: &str,
        id: &str,
    ) -> (Option<String>, Option<String>) {
        match site.family() {
            Family::Kemono => (
                Some(kemono::avatar_url(&self.http, site, service, id)),
                Some(kemono::banner_url(&self.http, site, service, id)),
            ),
            Family::OnlyHaven => (
                Some(onlyhaven::avatar_url(&self.http, site, service, id)),
                Some(onlyhaven::banner_url(&self.http, site, service, id)),
            ),
        }
    }

    pub(crate) fn row_to_creator(&self, r: &Row) -> r2d2_sqlite::rusqlite::Result<Creator> {
        let site = SiteId::parse(&r.get::<_, String>(0)?).unwrap_or(SiteId::Kemono);
        let service: String = r.get(1)?;
        let id: String = r.get(2)?;
        let (avatar_url, banner_url) = self.creator_images(site, &service, &id);
        Ok(Creator {
            site,
            service,
            id,
            name: r.get(3)?,
            display_name: r.get(4)?,
            indexed: r.get(5)?,
            updated: r.get(6)?,
            favorited: r.get(7)?,
            post_count: r.get(8)?,
            avatar_thumbhash: r.get(9)?,
            avatar_url,
            banner_url,
        })
    }

    pub fn upsert_creators(&self, creators: &[Creator]) -> Result<()> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO creators (site, service, id, name, display_name, indexed, updated, favorited, post_count, avatar_thumbhash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(site, service, id) DO UPDATE SET
                   name = excluded.name,
                   display_name = COALESCE(excluded.display_name, display_name),
                   indexed = CASE WHEN excluded.indexed > 0 THEN excluded.indexed ELSE indexed END,
                   updated = MAX(updated, excluded.updated),
                   favorited = CASE WHEN excluded.favorited > 0 THEN excluded.favorited ELSE favorited END,
                   post_count = COALESCE(excluded.post_count, post_count),
                   avatar_thumbhash = COALESCE(excluded.avatar_thumbhash, avatar_thumbhash)",
            )?;
            for c in creators {
                st.execute(params![
                    c.site.as_str(),
                    c.service,
                    c.id,
                    c.name,
                    c.display_name,
                    c.indexed,
                    c.updated,
                    c.favorited,
                    c.post_count,
                    c.avatar_thumbhash
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn local_creator(&self, site: SiteId, service: &str, id: &str) -> Result<Option<Creator>> {
        self.local_creator_on(&self.db.conn()?, site, service, id)
    }

    /// `local_creator` on a connection the caller already holds (taking a
    /// second one while holding the first can starve the pool).
    pub fn local_creator_on(
        &self,
        conn: &crate::db::Conn,
        site: SiteId,
        service: &str,
        id: &str,
    ) -> Result<Option<Creator>> {
        let sql = format!("SELECT {CREATOR_COLS} FROM creators c WHERE c.site = ?1 AND c.service = ?2 AND c.id = ?3");
        Ok(conn
            .query_row(&sql, params![site.as_str(), service, id], |r| {
                self.row_to_creator(r)
            })
            .optional()?)
    }

    pub fn index_status(&self) -> Result<Vec<IndexStatus>> {
        let conn = self.db.conn()?;
        let mut out = Vec::new();
        for site in SiteId::ALL.iter().filter(|s| s.keeps_creator_list()) {
            let creators: i64 = conn.query_row(
                "SELECT COUNT(*) FROM creators WHERE site = ?1",
                [site.as_str()],
                |r| r.get(0),
            )?;
            let paged = !site.has_creator_index();
            let key = |k: &str| format!("index.{}.{k}", site.as_str());
            out.push(IndexStatus {
                site: *site,
                creators,
                refreshed_at: self.index_refreshed_at(*site)?,
                refreshing: self.index_busy.lock().contains(site),
                complete: !paged || self.db.get_setting(&key("done"))?.is_some(),
                total: if paged {
                    self.db
                        .get_setting(&key("total"))?
                        .and_then(|v| v.parse().ok())
                } else {
                    None
                },
            });
        }
        Ok(out)
    }

    fn index_refreshed_at(&self, site: SiteId) -> Result<i64> {
        Ok(self
            .db
            .get_setting(&format!("index.{}.at", site.as_str()))?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0))
    }

    /// Download the site's full creator list into the local index.
    pub async fn refresh_index(self: &Arc<Self>, site: SiteId) -> Result<usize> {
        if !site.has_creator_index() {
            return self.load_creator_pages(site).await;
        }
        if !self.index_busy.lock().insert(site) {
            return Ok(0); // already running
        }
        let key = format!("index:{}", site.as_str());
        self.emit_job(
            "index",
            key.clone(),
            format!("Updating {} creator list…", site.label()),
            false,
        );
        let result = async {
            let creators = kemono::creator_index(&self.http, site).await?;
            let n = creators.len();
            let core = self.clone();
            tauri::async_runtime::spawn_blocking(move || -> Result<()> {
                // Keep the writer available between batches. A partial refresh
                // is safe to repeat; only record freshness after the last batch.
                for batch in creators.chunks(500) {
                    core.upsert_creators(batch)?;
                }
                core.db.set_setting(&format!("index.{}.at", site.as_str()), &now().to_string())
            })
            .await
            .map_err(|e| Error::other(e.to_string()))??;
            Ok::<usize, Error>(n)
        }
        .await;
        self.index_busy.lock().remove(&site);
        match &result {
            Ok(n) => self.emit_job(
                "index",
                key,
                format!("{} creator list updated ({n} creators)", site.label()),
                true,
            ),
            Err(e) => self.emit_job(
                "index",
                key,
                format!("{} creator list failed: {e}", site.label()),
                true,
            ),
        }
        result
    }

    /// Make sure the local index exists; refresh in the background when stale.
    pub(crate) async fn ensure_index(self: &Arc<Self>, site: SiteId) -> Result<()> {
        if !site.has_creator_index() {
            self.ensure_creator_pages(site);
            return Ok(());
        }
        let at = self.index_refreshed_at(site)?;
        if at == 0 {
            self.refresh_index(site).await?;
        } else if now() - at > INDEX_MAX_AGE {
            let me = self.clone();
            tauri::async_runtime::spawn(async move {
                let _ = me.refresh_index(site).await;
            });
        }
        Ok(())
    }

    /// Start loading (or catching up) a page-by-page creator list in the
    /// background when it's due: a first pass that stopped picks up again
    /// after a while, a finished list catches up about once an hour.
    pub(crate) fn ensure_creator_pages(self: &Arc<Self>, site: SiteId) {
        if site.has_creator_index()
            || !self.settings().site_enabled(site)
            || self.index_busy.lock().contains(&site)
        {
            return;
        }
        let Ok(at) = self.index_refreshed_at(site) else {
            return;
        };
        let done = self
            .db
            .get_setting(&format!("index.{}.done", site.as_str()))
            .ok()
            .flatten()
            .is_some();
        let wait = if done { PAGED_CATCH_UP_EVERY } else { PAGED_RETRY_AFTER };
        if at != 0 && now() - at < wait {
            return;
        }
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = me.load_pages(site, false).await {
                log::info!("{} creator list: {e}", site.as_str());
            }
        });
    }

    /// Load the creator list of a site without a published index (cum.st)
    /// from its "recently updated" pages. The first pass goes through every
    /// creator with content at a slow, uneven pace (a couple of hours), saving
    /// its place after each page; after that a run only reads from the top
    /// until it reaches what the last run had. Requests also keep to the
    /// site's request gap (the HTTP client enforces it). Returns how many
    /// creators were read.
    pub async fn load_creator_pages(&self, site: SiteId) -> Result<usize> {
        self.load_pages(site, true).await
    }

    async fn load_pages(&self, site: SiteId, shown: bool) -> Result<usize> {
        if site.has_creator_index() || !self.index_busy.lock().insert(site) {
            return Ok(0);
        }
        let job = format!("index:{}", site.as_str());
        if shown {
            self.emit_job(
                "index",
                job.clone(),
                format!("Updating the {} creator list…", site.label()),
                false,
            );
        }
        let result = self.load_pages_inner(site).await;
        self.index_busy.lock().remove(&site);
        let _ = self
            .db
            .set_setting(&format!("index.{}.at", site.as_str()), &now().to_string());
        let message = match &result {
            Ok(n) => format!("{} creator list updated ({n} creators read)", site.label()),
            Err(e) => format!("{} creator list stopped: {e}", site.label()),
        };
        if shown {
            self.emit_job("index", job, message, true);
        } else {
            log::info!("{message}");
            let _ = self.app.emit("index-progress", site);
        }
        result
    }

    async fn load_pages_inner(&self, site: SiteId) -> Result<usize> {
        let key = |k: &str| format!("index.{}.{k}", site.as_str());
        let get = |k: &str| -> Result<Option<i64>> {
            Ok(self.db.get_setting(&key(k))?.and_then(|v| v.parse().ok()))
        };
        let newest = get("newest")?.unwrap_or(0);
        let done = get("done")?.is_some();
        let page = crate::sites::onlyhaven::PAGE_SIZE;
        let mut read = 0usize;
        let mut top = newest;
        let mut pace = Pace::new();

        // Catch up: from the top down to an hour before the newest update
        // the last run saw (the list moves while it's read).
        if newest > 0 {
            let mut offset = 0;
            let mut pages = 0;
            loop {
                if !self.settings().site_enabled(site) {
                    break;
                }
                let (items, total) = onlyhaven::updated_creators(&self.http, site, offset).await?;
                if let Some(t) = total {
                    self.db.set_setting(&key("total"), &t.to_string())?;
                }
                self.upsert_creators(&items)?;
                read += items.len();
                top = top.max(items.iter().map(|c| c.updated).max().unwrap_or(0));
                let oldest = items.iter().map(|c| c.updated).min().unwrap_or(0);
                if (items.len() as i64) < page || oldest < newest - 3600 {
                    break;
                }
                offset += items.len() as i64;
                pages += 1;
                // A long way behind (weeks away): back to the slow pace.
                if pages > PAGED_FAST_PAGES {
                    pace.slow().await;
                } else {
                    pace.fast().await;
                }
            }
            self.db.set_setting(&key("newest"), &top.to_string())?;
        }

        // The first pass, from where it stopped (a page back: the list only
        // moves down while it's read, so nothing is skipped).
        if !done {
            let mut offset = (get("offset")?.unwrap_or(0) - page).max(0);
            loop {
                if !self.settings().site_enabled(site) {
                    break;
                }
                let (items, total) = onlyhaven::updated_creators(&self.http, site, offset).await?;
                if let Some(t) = total {
                    self.db.set_setting(&key("total"), &t.to_string())?;
                }
                self.upsert_creators(&items)?;
                read += items.len();
                top = top.max(items.iter().map(|c| c.updated).max().unwrap_or(0));
                offset += items.len() as i64;
                self.db.set_setting(&key("offset"), &offset.to_string())?;
                self.db.set_setting(&key("newest"), &top.to_string())?;
                let _ = self.app.emit("index-progress", site);
                if (items.len() as i64) < page || total.is_some_and(|t| offset >= t) {
                    self.db.set_setting(&key("done"), &now().to_string())?;
                    break;
                }
                pace.slow().await;
            }
        }
        Ok(read)
    }

    pub async fn search_creators(
        self: &Arc<Self>,
        site: SiteId,
        q: CreatorQuery,
    ) -> Result<Page<Creator>> {
        if !site.has_creator_index() {
            let mut q = q;
            if q.service
                .as_deref()
                .is_none_or(|s| s.is_empty() || s == "all")
            {
                if let Some(shown) = self.settings().visible_services(site) {
                    q.service = Some(shown.join(","));
                }
            }
            let mut page = onlyhaven::search_creators(&self.http, site, &q).await?;
            self.upsert_creators(&page.items)?;
            let settings = self.settings();
            page.items.retain(|c| {
                !self.is_blacklisted(site, &c.service, &c.id)
                    && !settings.service_hidden(site, &c.service)
            });
            return Ok(page);
        }
        self.ensure_index(site).await?;
        let core = self.clone();
        tauri::async_runtime::spawn_blocking(move || core.search_cached_creators(site, q))
            .await.map_err(|e| Error::other(e.to_string()))?
    }

    fn search_cached_creators(&self, site: SiteId, q: CreatorQuery) -> Result<Page<Creator>> {
        let limit = if q.limit > 0 { q.limit.min(200) } else { 60 };
        let term = q.q.as_deref().map(str::trim).unwrap_or("");
        let order = match q.sort.as_deref() {
            Some("updated") => "c.updated DESC",
            Some("name") => "c.name COLLATE NOCASE ASC",
            Some("indexed") => "c.indexed DESC",
            _ => "c.favorited DESC",
        };
        let service = q
            .service
            .as_deref()
            .filter(|s| !s.is_empty() && *s != "all");

        let mut args = vec![site.as_str().to_string()];
        let service_sql = if let Some(service) = service {
            args.push(service.to_string());
            " AND c.service = ?2"
        } else {
            ""
        };
        let term_index = args.len() + 1;
        let filter = crate::creator_search::name_filter(term, &mut args, "site = ?1");
        let hidden: Vec<String> = site
            .services()
            .iter()
            .filter(|sv| self.settings().service_hidden(site, sv))
            .map(|sv| {
                format!(
                    "'{}'",
                    sv.replace(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_', "")
                )
            })
            .collect();
        let hidden_sql = if hidden.is_empty() {
            String::new()
        } else {
            format!(" AND c.service NOT IN ({})", hidden.join(","))
        };
        let where_ = format!(
            "c.site = ?1{service_sql}{hidden_sql} AND {filter}
             AND NOT EXISTS (SELECT 1 FROM blacklist b
                             WHERE b.site = c.site AND b.service = c.service AND b.creator_id = c.id)"
        );
        let rank = if term.is_empty() {
            String::new()
        } else {
            format!("(lower(c.name) = lower(?{term_index})) DESC, ")
        };
        let conn = self.db.conn()?;
        let total: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM creators c WHERE {where_}"),
            params_from_iter(args.iter()),
            |r| r.get(0),
        )?;
        let sql = format!(
            "SELECT {CREATOR_COLS} FROM creators c WHERE {where_}
             ORDER BY {rank}{order}, c.rowid LIMIT ?{} OFFSET ?{}",
            args.len() + 1,
            args.len() + 2,
        );
        args.extend([limit.to_string(), q.offset.to_string()]);
        let mut st = conn.prepare(&sql)?;
        let items = st
            .query_map(params_from_iter(args.iter()), |r| self.row_to_creator(r))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Page {
            has_more: q.offset + (items.len() as i64) < total,
            offset: q.offset,
            next_offset: q.offset + items.len() as i64,
            total: Some(total),
            items,
        })
    }

    pub async fn creator(&self, site: SiteId, service: &str, id: &str) -> Result<Creator> {
        let fetched = match site.family() {
            Family::Kemono => kemono::profile(&self.http, site, service, id).await,
            Family::OnlyHaven => onlyhaven::profile(&self.http, site, service, id).await,
        };
        match fetched {
            Ok(c) => {
                self.upsert_creators(std::slice::from_ref(&c))?;
                // Merge in fields only the index carries (e.g. favorite count).
                Ok(self
                    .local_creator(site, service, id)?
                    .map(|mut l| {
                        l.post_count = c.post_count.or(l.post_count);
                        l
                    })
                    .unwrap_or(c))
            }
            Err(e) => self.local_creator(site, service, id)?.ok_or(e),
        }
    }

    pub async fn creator_name(&self, site: SiteId, service: &str, id: &str) -> String {
        if let Ok(Some(c)) = self.local_creator(site, service, id) {
            return c.name;
        }
        match self.creator(site, service, id).await {
            Ok(c) => c.name,
            Err(_) => id.to_string(),
        }
    }

    // ---- posts --------------------------------------------------------------

    pub fn store_post_data(&self, p: &Post) -> Result<()> {
        self.store_posts(std::slice::from_ref(p))
    }

    pub(crate) fn store_posts(&self, posts: &[Post]) -> Result<()> {
        // A post's detail replaces the cached one: carry its earlier
        // versions over (and the cached copy, if the post changed).
        let kept: Vec<Option<Post>> = posts
            .iter()
            .map(|p| {
                p.is_detail.then(|| {
                    let mut p = p.clone();
                    self.keep_revisions(&mut p);
                    p
                })
            })
            .collect();
        let prepared = posts
            .iter()
            .zip(&kept)
            .map(|(p, kept)| {
                let p = kept.as_ref().unwrap_or(p);
                Ok((p, serde_json::to_string(p)?))
            })
            .collect::<Result<Vec<_>>>()?;
        if prepared.is_empty() {
            return Ok(());
        }
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO posts (site, service, creator_id, id, title, published, has_detail, data, fetched_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(site, service, creator_id, id) DO UPDATE SET
                   title = excluded.title,
                   -- When the post's full copy was last read (a list doesn't renew it).
                   fetched_at = CASE WHEN excluded.has_detail >= has_detail THEN excluded.fetched_at ELSE fetched_at END,
                   published = CASE WHEN excluded.published > 0 THEN excluded.published ELSE published END,
                   data = CASE WHEN excluded.has_detail >= has_detail THEN excluded.data ELSE data END,
                   has_detail = MAX(has_detail, excluded.has_detail)",
            )?;
            // What creator stats read of a post (date, files' kinds and
            // sizes): when it changes, the creator's posts_gen goes up.
            let mut shape = tx.prepare_cached(
                "SELECT p.published, (SELECT group_concat(ifnull(json_extract(f.value, '$.kind'), '') || ':' ||
                                                          ifnull(json_extract(f.value, '$.size'), ''), ',')
                                      FROM json_each(p.data, '$.files') f)
                 FROM posts p WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND id = ?4",
            )?;
            let mut changed: HashSet<(SiteId, &str, &str)> = HashSet::new();
            for (p, data) in prepared {
                crate::mirrors::record(&tx, p)?;
                let key = params![p.site.as_str(), p.service, p.creator_id, p.id];
                let mut read_shape = || -> r2d2_sqlite::rusqlite::Result<Option<(i64, Option<String>)>> {
                    shape.query_row(key, |r| Ok((r.get(0)?, r.get(1)?))).optional()
                };
                let before = read_shape()?;
                st.execute(params![
                    p.site.as_str(),
                    p.service,
                    p.creator_id,
                    p.id,
                    p.title,
                    p.best_date(),
                    p.is_detail as i64,
                    data,
                    now()
                ])?;
                let after = read_shape()?;
                if before != after && changed.insert((p.site, p.service.as_str(), p.creator_id.as_str())) {
                    posts_changed(&tx, p.site.as_str(), &p.service, &p.creator_id)?;
                }
            }
        }
        tx.commit()?;
        drop(conn);
        self.note_previews(posts);
        // Every post that passes through is looked at for links to hosts
        // StashDDL can't download from (lists too, as far as they go).
        for p in posts {
            self.log_unsupported_links(p);
        }
        Ok(())
    }

    /// Fetch a post's full version and store it (no file host lookups):
    /// for reading posts in the background.
    pub async fn fetch_post_detail(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Result<()> {
        self.fetch_post_detail_with_ttl(site, service, creator_id, post_id, Some(Duration::from_secs(3600))).await
    }

    async fn fetch_post_detail_with_ttl(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
        ttl: Option<Duration>,
    ) -> Result<()> {
        let mut p = match site.family() {
            Family::Kemono => kemono::post_with_ttl(&self.http, site, service, creator_id, post_id, ttl).await?,
            Family::OnlyHaven => {
                onlyhaven::post_with_ttl(&self.http, site, service, creator_id, post_id, ttl).await?
            }
        };
        self.keep_revisions(&mut p);
        self.store_posts(std::slice::from_ref(&p))?;
        self.cache_site_links(&p);
        if let Err(e)=self.queue_preview_upgrade(&p) {
            log::warn!("queueing unlocked preview post {post_id}: {e}");
        }
        Ok(())
    }

    pub(crate) fn cached_post(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Result<Option<Post>> {
        Self::cached_post_on(&self.db.conn()?, site, service, creator_id, post_id)
    }

    pub(crate) fn cached_post_on(
        conn: &crate::db::Conn,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Result<Option<Post>> {
        Ok(conn
            .query_row(
                "SELECT data FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND id = ?4",
                params![site.as_str(), service, creator_id, post_id],
                |r| json_col::<Post>(r.get(0)?),
            )
            .optional()?)
    }

    pub async fn creator_posts(
        &self,
        site: SiteId,
        service: &str,
        id: &str,
        q: &PostQuery,
        ttl: Option<Duration>,
    ) -> Result<Page<Post>> {
        // A complete, up-to-date stored list: page through it locally. The
        // first page looks at the creator's "updated" time (the profile is
        // cached for a few minutes); later pages trust the stored one.
        if self.creator_sync(site, service, id)?.is_some() {
            let updated = if q.offset == 0 {
                self.creator(site, service, id)
                    .await
                    .map(|c| c.updated)
                    .unwrap_or(0)
            } else {
                self.local_creator(site, service, id)?
                    .map(|c| c.updated)
                    .unwrap_or(0)
            };
            if let Some(page) = self.stored_posts_page(site, service, id, q, updated)? {
                return Ok(page);
            }
        }
        self.fetch_creator_posts(site, service, id, q, ttl).await
    }

    /// A page of a creator's posts from the site (stored as they come).
    async fn fetch_creator_posts(
        &self,
        site: SiteId,
        service: &str,
        id: &str,
        q: &PostQuery,
        ttl: Option<Duration>,
    ) -> Result<Page<Post>> {
        let page = match site.family() {
            Family::Kemono => kemono::creator_posts(&self.http, site, service, id, q, ttl).await?,
            Family::OnlyHaven => {
                onlyhaven::creator_posts(&self.http, site, service, id, q, ttl).await?
            }
        };
        self.store_posts(&page.items)?;
        if let Err(e)=Box::pin(self.recheck_changed_previews(&page.items)).await {
            log::warn!("re-checking changed preview posts: {e}");
        }
        // The site's search only knows title/text words; an ID, a date or a
        // pasted folder name finds nothing there, so look in the stored posts.
        let term = q.q.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let tagged = q.tag.as_deref().is_some_and(|t| !t.trim().is_empty());
        if let Some(term) = term.filter(|_| page.items.is_empty() && q.offset == 0 && !tagged) {
            let local = self.search_stored_posts(site, Some((service, id)), term, 0)?;
            if !local.items.is_empty() {
                return Ok(local);
            }
        }
        Ok(page)
    }

    /// A creator's tags, most used first.
    pub async fn creator_tags(
        &self,
        site: SiteId,
        service: &str,
        id: &str,
    ) -> Result<Vec<TagCount>> {
        let mut tags = match site.family() {
            Family::Kemono => kemono::creator_tags(&self.http, site, service, id).await?,
            Family::OnlyHaven => onlyhaven::creator_tags(&self.http, site, service, id).await?,
        };
        tags.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.label.cmp(&b.label)));
        Ok(tags)
    }

    /// The site's most used tags (none for sites without a tag feed).
    pub async fn site_tags(&self, site: SiteId) -> Result<Vec<TagCount>> {
        if !site.has_tag_feed() {
            return Ok(Vec::new());
        }
        match site.family() {
            Family::Kemono => kemono::site_tags(&self.http, site).await,
            Family::OnlyHaven => onlyhaven::site_tags(&self.http, site).await,
        }
    }

    pub async fn posts(&self, site: SiteId, q: &PostQuery) -> Result<Page<Post>> {
        let mut q = q.clone();
        if site.family() == Family::OnlyHaven
            && q.service
                .as_deref()
                .is_none_or(|s| s.is_empty() || s == "all")
        {
            if let Some(shown) = self.settings().visible_services(site) {
                q.service = Some(shown.join(","));
            }
        }
        let q = &q;
        let term = q.q.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let page = match site.family() {
            // The site ignores the search text: search the posts we've stored.
            _ if term.is_some() && !site.has_post_search() => {
                self.search_stored_posts(site, None, term.unwrap_or(""), q.offset)?
            }
            Family::Kemono => kemono::posts(&self.http, site, q).await?,
            Family::OnlyHaven => onlyhaven::posts(&self.http, site, q).await?,
        };
        // Nothing from the site's search (an ID, a date, a pasted folder
        // name): try the stored posts.
        let page = match term {
            Some(t)
                if page.items.is_empty()
                    && q.offset == 0
                    && site.has_post_search()
                    && q.tag.as_deref().is_none_or(|t| t.trim().is_empty()) =>
            {
                let local = self.search_stored_posts(site, None, t, 0)?;
                if local.items.is_empty() {
                    page
                } else {
                    local
                }
            }
            _ => page,
        };
        self.store_posts(&page.items)?;
        let mut page = page;
        let settings = self.settings();
        page.items.retain(|p| {
            !self.is_blacklisted(site, &p.service, &p.creator_id)
                && !settings.service_hidden(site, &p.service)
        });
        // The Kemono feed has no creator names; fill them from the local index.
        for p in page.items.iter_mut().filter(|p| p.creator_name.is_none()) {
            p.creator_name = self
                .local_creator(site, &p.service, &p.creator_id)?
                .map(|c| c.name);
        }
        Ok(page)
    }

    /// Posts already stored locally (followed, browsed, downloaded) matching
    /// every word of `term`, newest first. A word matches the title, the
    /// text, the post ID, or the date ("2024", "2024-05", "2024-05-08"), so a
    /// pasted folder name like "2024-05-08 Title [12345]" finds its post.
    fn search_stored_posts(
        &self,
        site: SiteId,
        creator: Option<(&str, &str)>,
        term: &str,
        offset: i64,
    ) -> Result<Page<Post>> {
        const PAGE: i64 = 50;
        let raw: Vec<&str> = term
            .split_whitespace()
            .map(|w| w.trim_matches(|c: char| "[](){}\"'".contains(c)))
            .filter(|w| !w.is_empty())
            .take(12)
            .collect();
        let like = |w: &str| {
            format!(
                "%{}%",
                w.replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            )
        };
        let mut args: Vec<String> = vec![site.as_str().to_string()];
        let mut sql = String::from("SELECT data FROM posts WHERE site = ?1");
        if let Some((service, id)) = creator {
            args.push(service.to_string());
            args.push(id.to_string());
            sql.push_str(" AND service = ?2 AND creator_id = ?3");
        }
        for w in raw {
            args.push(like(w));
            let l = args.len();
            args.push(w.to_string());
            let e = args.len();
            sql.push_str(&format!(
                " AND (title LIKE ?{l} ESCAPE '\\' OR json_extract(data, '$.text') LIKE ?{l} ESCAPE '\\'
                       OR id = ?{e} OR (published > 0 AND strftime('%Y-%m-%d', published, 'unixepoch') LIKE ?{e} || '%'))"
            ));
        }
        sql.push_str(&format!(
            " ORDER BY published DESC LIMIT {} OFFSET {}",
            PAGE + 1,
            offset.max(0)
        ));
        let conn = self.db.conn()?;
        let mut st = conn.prepare(&sql)?;
        let mut items: Vec<Post> = st
            .query_map(r2d2_sqlite::rusqlite::params_from_iter(args.iter()), |r| {
                json_col::<Post>(r.get(0)?)
            })?
            .filter_map(|r| r.ok())
            .collect();
        let has_more = items.len() as i64 > PAGE;
        items.truncate(PAGE as usize);
        Ok(Page {
            has_more,
            offset,
            next_offset: offset + items.len() as i64,
            total: None,
            items,
        })
    }

    pub async fn post(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Result<Post> {
        let fetched = match site.family() {
            Family::Kemono => kemono::post(&self.http, site, service, creator_id, post_id).await,
            Family::OnlyHaven => {
                onlyhaven::post(&self.http, site, service, creator_id, post_id).await
            }
        };
        let p = match fetched {
            Ok(mut p) => {
                self.keep_revisions(&mut p);
                self.store_posts(std::slice::from_ref(&p))?;
                self.cache_site_links(&p);
                if let Err(e)=self.queue_preview_upgrade(&p) {
                    log::warn!("queueing unlocked preview post {post_id}: {e}");
                }
                p
            }
            Err(e) => self
                .cached_post(site, service, creator_id, post_id)?
                .ok_or(e)?,
        };
        self.finish_post(p).await
    }

    /// A post the page can use without asking the site: its stored full
    /// copy, kept until the post cache is full (downloaded posts always).
    /// With `list_ok`, the copy from a creator's stored post list also does
    /// (files complete, text maybe shortened) when that list is kept up to
    /// date (a followed or fully read creator). With the copy: how long ago
    /// the site was last asked.
    pub(crate) fn stored_post(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
        list_ok: bool,
    ) -> Result<Option<(Post, i64)>> {
        let row = self
            .db
            .conn()?
            .query_row(
                "SELECT data, has_detail, fetched_at FROM posts
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND id = ?4",
                params![site.as_str(), service, creator_id, post_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, i64>(2)?)),
            )
            .optional()?;
        let Some((data, detail, fetched)) = row else {
            return Ok(None);
        };
        let ok = detail || (list_ok && self.creator_sync(site, service, creator_id)?.is_some());
        Ok(if ok { serde_json::from_str(&data).ok().map(|p| (p, now() - fetched)) } else { None })
    }

    /// The post page's copy of a post: the stored one when there is one (see
    /// `stored_post`), else fetched; `force` always asks the site. A stored
    /// copy the site wasn't asked about for `post_recheck_days` is read
    /// again in the background, so an edit shows the next time it opens.
    pub async fn post_cached_first(
        self: &Arc<Self>,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
        list_ok: bool,
        force: bool,
    ) -> Result<Post> {
        if force {
            return self.post(site, service, creator_id, post_id).await;
        }
        match self.stored_post(site, service, creator_id, post_id, list_ok)? {
            Some((p, age)) => {
                let days = self.settings().post_recheck_days as i64;
                if days > 0 && age > days * 24 * 3600 {
                    let (core, service, cid, pid) =
                        (self.clone(), service.to_string(), creator_id.to_string(), post_id.to_string());
                    tauri::async_runtime::spawn(async move {
                        if let Err(e) = core.post(site, &service, &cid, &pid).await {
                            log::info!("re-checking stored post {pid}: {e}");
                        }
                    });
                }
                self.finish_post(p).await
            }
            None => self.post(site, service, creator_id, post_id).await,
        }
    }

    /// Bytes of stored post data: all of it, and the part kept regardless
    /// of the limit (downloaded or queued posts).
    pub fn post_cache_bytes(&self) -> Result<(u64, u64)> {
        Ok(self.db.conn()?.query_row(
            "SELECT COALESCE(SUM(LENGTH(data)), 0),
                    COALESCE(SUM(CASE WHEN EXISTS(SELECT 1 FROM library_posts l WHERE l.site = posts.site
                       AND l.service = posts.service AND l.creator_id = posts.creator_id AND l.post_id = posts.id)
                     THEN LENGTH(data) ELSE 0 END), 0)
             FROM posts",
            [],
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
        )?)
    }

    /// Keep the stored post data under `cap_mb`: the posts the site was
    /// asked about longest ago go first, never a downloaded (or queued) one.
    /// A creator whose stored post list loses posts is read in full again
    /// the next time it's needed. Returns (bytes now, posts removed).
    pub fn prune_post_cache(&self, cap_mb: u64) -> Result<(u64, usize)> {
        let (total, _) = self.post_cache_bytes()?;
        let cap = cap_mb.saturating_mul(1024 * 1024);
        if total <= cap {
            return Ok((total, 0));
        }
        let mut over = (total - cap) as i64;
        // Find candidates using a read snapshot, then release it before
        // requesting the write lock. Never upgrade a stale WAL snapshot.
        let gone = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT site, service, creator_id, id, LENGTH(data), fetched_at FROM posts
                 WHERE NOT EXISTS(SELECT 1 FROM library_posts l WHERE l.site = posts.site
                   AND l.service = posts.service AND l.creator_id = posts.creator_id AND l.post_id = posts.id)
                   AND NOT EXISTS(SELECT 1 FROM downloads d WHERE d.site=posts.site AND d.service=posts.service
                     AND d.creator_id=posts.creator_id AND d.post_id=posts.id AND d.status IN ('queued','active','paused'))
                 ORDER BY fetched_at",
            )?;
            let mut rows = st.query([])?;
            let mut gone: Vec<(String, String, String, String, i64)> = Vec::new();
            while over > 0 {
                let Some(r) = rows.next()? else { break };
                over -= r.get::<_, i64>(4)?;
                gone.push((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(5)?));
            }
            gone
        };
        let mut removed = 0;
        for batch in gone.chunks(128) {
            let mut conn = self.db.conn()?;
            let tx = conn.write_transaction()?;
            {
                // Recheck in the write transaction: a refresh, download or
                // existing library reference may have arrived during the scan.
                let mut del = tx.prepare_cached(
                    "DELETE FROM posts WHERE site=?1 AND service=?2 AND creator_id=?3 AND id=?4 AND fetched_at=?5
                     AND NOT EXISTS(SELECT 1 FROM library_posts l WHERE l.site=posts.site AND l.service=posts.service
                       AND l.creator_id=posts.creator_id AND l.post_id=posts.id)
                     AND NOT EXISTS(SELECT 1 FROM downloads d WHERE d.site=posts.site AND d.service=posts.service
                       AND d.creator_id=posts.creator_id AND d.post_id=posts.id AND d.status IN ('queued','active','paused'))",
                )?;
                let mut unsync = tx.prepare_cached(
                    "DELETE FROM creator_sync WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                )?;
                let mut done = HashSet::new();
                for (site, service, cid, id, fetched_at) in batch {
                    if del.execute(params![site, service, cid, id, fetched_at])? == 0 { continue; }
                    removed += 1;
                    posts_changed(&tx, site, service, cid)?;
                    if done.insert((site, service, cid)) {
                        unsync.execute(params![site, service, cid])?;
                    }
                }
            }
            tx.commit()?;
            drop(conn);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Ok((self.post_cache_bytes()?.0, removed))
    }

    /// Upgrade old indexes that counted an explicitly marked preview as full.
    /// Never delete a file or alter the original hash.
    fn note_preview_downloads(&self, post: &Post) -> Result<()> {
        let conn = self.db.conn()?;
        let mut lib = conn.prepare_cached(
            "UPDATE library_files SET quality = 'preview' WHERE site = ?1 AND service = ?2
               AND creator_id = ?3 AND post_id = ?4 AND url = ?5 AND quality IS NULL",
        )?;
        let mut queue = conn.prepare_cached(
            "UPDATE downloads SET quality = 'preview' WHERE site = ?1 AND service = ?2
               AND creator_id = ?3 AND post_id = ?4 AND url = ?5 AND quality IS NULL AND status = 'done'",
        )?;
        for f in post.files.iter().filter(|f| post.is_preview_attachment(f)) {
            let key = params![post.site.as_str(), post.service, post.creator_id, post.id, f.url];
            lib.execute(key)?;
            queue.execute(key)?;
        }
        Ok(())
    }

    /// What every copy of a post gets before it's shown: the creator's name,
    /// links' files, passwords, and the rules' skips and versions.
    async fn finish_post(&self, mut p: Post) -> Result<Post> {
        let (site, service, creator_id, post_id) = (
            p.site,
            p.service.clone(),
            p.creator_id.clone(),
            p.id.clone(),
        );
        let (service, creator_id, post_id) =
            (service.as_str(), creator_id.as_str(), post_id.as_str());
        if p.creator_name.is_none() {
            p.creator_name = self
                .local_creator(site, service, creator_id)?
                .map(|c| c.name);
        }
        self.add_post_extras(&mut p).await;
        self.classify_preview_copy(&mut p)?;
        if p.preview.is_some() || p.files.iter().any(|f| f.preview_only) {
            self.note_preview_downloads(&p)?;
        }
        p.skipped = self.skip_list(&p);
        p.versions = self.file_rules_of(&p).pairs;
        p.auto_tags = Some(self.auto_tags(&p)).filter(|t| !t.is_empty());
        // Files found on other hosts count towards an already-downloaded
        // post (so it shows as incomplete until they're downloaded too);
        // skipped files don't.
        if let Ok(conn) = self.db.conn() {
            let missing = Self::external_attachments_on(&conn, &p, &self.settings())?.missing;
            let mut wanted = p.files.len().saturating_sub(p.skipped.len()) + missing;
            if !p.skipped.is_empty()
                && p.files
                    .iter()
                    .any(|f| crate::external::detect(&f.url).is_some())
            {
                // If a full file was found after its preview had been saved,
                // that existing preview can't count in place of the new file.
                let local = self.library_for_post(&conn, site, service, creator_id, post_id)?;
                wanted += p
                    .files
                    .iter()
                    .filter(|f| {
                        p.skipped.iter().any(|x| x.url == f.url) && Self::file_in_library(&local, f)
                    })
                    .count();
            }
            let _ = conn.execute(
                "UPDATE library_posts SET file_count = ?5
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                params![site.as_str(), service, creator_id, post_id, wanted as i64],
            );
        }
        Ok(p)
    }

    /// Earlier versions stay with the post: the ones cached before (the site
    /// may drop them), and the cached copy itself when the post changed
    /// since (for sites that don't keep versions).
    fn keep_revisions(&self, p: &mut Post) {
        let Ok(Some(old)) = self.cached_post(p.site, &p.service, &p.creator_id, &p.id) else {
            return;
        };
        let mut older = old.revisions.clone();
        if old.is_detail {
            let id = format!("local-{}", now());
            if let Some(r) = crate::revisions::diff(p, &old, id, 0, now()) {
                log::info!(
                    "post {} changed since it was cached; keeping the earlier version",
                    p.id
                );
                older.push(r);
            }
        }
        crate::revisions::merge(p, older);
        if hydrus_relevant(&old) != hydrus_relevant(p) {
            crate::hydrus_push::post_changed(self, p);
        }
    }

    /// Passwords from the post text, and files the post links to on other
    /// hosts (MEGA, Google Drive, ...) added to its file list.
    pub async fn add_post_extras(&self, p: &mut Post) {
        let names: Vec<String> = p.files.iter().map(|f| f.name.clone()).collect();
        p.passwords = crate::passwords::find(p.html.as_deref(), &p.text, &names);
        // Passwords only an earlier version mentions are worth trying too.
        for pw in p.revisions.iter().flat_map(|r| r.passwords.iter()) {
            if !p.passwords.contains(pw) {
                p.passwords.push(pw.clone());
            }
        }
        self.log_unsupported_links(p);
        if !self.settings().download_external_links {
            return;
        }
        let links = crate::external::post_links(&p);
        let mut found = Vec::new();
        // The post opens after this at the latest, with whatever was listed;
        // a host that's too slow is tried again a little later.
        let deadline = tokio::time::Instant::now() + EXTRAS_TIME_LIMIT;
        for (link_index, link) in links.into_iter().enumerate() {
            let host = crate::external::detect(&link).filter(|h| {
                matches!(h, crate::external::Host::Mega | crate::external::Host::Gofile | crate::external::Host::Filen
                    | crate::external::Host::Workupload | crate::external::Host::CatboxCloud | crate::external::Host::FilesFm)
            });
            let report = |phase: &str, count: usize| {
                if let Some(host) = host {
                    // Do not put the share URL, host errors or passwords in UI events.
                    let _ = self.app.emit("post-link-progress", serde_json::json!({
                        "site": p.site, "service": p.service, "creatorId": p.creator_id,
                        "postId": p.id, "host": host.label(), "linkIndex": link_index, "phase": phase, "count": count,
                    }));
                }
            };
            let progress = |event| match event {
                crate::external::ListingProgress::TryingPassword => report("password", 0),
                crate::external::ListingProgress::Listing(n) => report("listing", n),
            };
            report("checking", 0);
            match tokio::time::timeout_at(deadline, self.external_files(&link, &p.passwords, &progress)).await
            {
                Ok(Ok(files)) => {
                    report(if crate::external::mega_is_protected(&link) { "verified" } else { "found" }, files.len());
                    self.note_locked_link(p, &link, None);
                    found.extend(files);
                }
                Ok(Err(e)) => {
                    let phase = if matches!(e, Error::SourceLimit { .. }) {
                        "rate-limit"
                    } else if e.to_string() == SLOW_HOST {
                        "timeout"
                    } else if crate::locked_links::password_failure(&e.to_string()).is_some() {
                        self.note_locked_link(p, &link, Some(&e));
                        "locked"
                    } else {
                        "failed"
                    };
                    report(phase, 0);
                    log::info!("{}: {e}", crate::filen::log_label(&link));
                }
                Err(_) => {
                    report("timeout", 0);
                    log::info!("{}: no answer in time", crate::filen::log_label(&link));
                    let _ = self.db.conn().map(|c| {
                        c.execute(
                            "INSERT OR REPLACE INTO external_links (link, files, error, fetched_at) VALUES (?1, NULL, ?2, ?3)",
                            params![link, SLOW_HOST, now()],
                        )
                    });
                }
            }
        }
        merge_external_files(p, found);
        // Links only earlier versions had: their files are listed with that
        // version (an old link may still work when the new one doesn't).
        for ri in 0..p.revisions.len() {
            let links = p.revisions[ri].links.clone();
            let mut found = Vec::new();
            for link in links {
                match tokio::time::timeout_at(deadline, self.external_files(&link, &p.passwords, &|_| {}))
                    .await
                {
                    Ok(Ok(files)) => {
                        self.note_locked_link(p, &link, None);
                        found.extend(files);
                    }
                    Ok(Err(e)) => {
                        self.note_locked_link(p, &link, Some(&e));
                        log::info!("{} (earlier version): {e}", crate::filen::log_label(&link));
                    }
                    Err(_) => break,
                }
            }
            if found.is_empty() {
                continue;
            }
            let mut scratch = p.clone();
            scratch
                .files
                .extend(p.revisions.iter().flat_map(|r| r.files.iter().cloned()));
            let before = scratch.files.len();
            merge_external_files(&mut scratch, found);
            p.revisions[ri].files.extend(scratch.files.drain(before..));
        }
    }

    /// Passwords written in the post a downloaded file belongs to.
    /// The password Kemono/Coomer keep for a downloaded archive, by its hash.
    pub async fn site_archive_password(&self, library_id: i64) -> Option<String> {
        type Row = (String, String, String, String, String, Option<String>);
        let (site, service, creator_id, post_id, url, sha): Row = self
            .db
            .conn()
            .ok()?
            .query_row(
                "SELECT site, service, creator_id, post_id, url, sha256 FROM library_files WHERE id = ?1",
                [library_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .ok()?;
        let site = SiteId::parse(&site).ok()?;
        let hash = kemono::sha_from_path(&url).or(sha)?.to_ascii_lowercase();
        if site == SiteId::Pawchive {
            // Passwords users entered on the site, per archive.
            return kemono::page_archive_passwords(
                &self.http,
                site,
                &service,
                &creator_id,
                &post_id,
            )
            .await
            .ok()?
            .remove(&hash);
        }
        if !matches!(site, SiteId::Kemono | SiteId::Coomer) {
            return None;
        }
        kemono::archive_password(&self.http, site, &hash)
            .await
            .ok()
            .flatten()
    }

    /// An archive was extracted into `folder`: remember where, and with
    /// `delete`, delete the archive (every volume of a split one). The
    /// library then points at the folder, so the post still counts as
    /// downloaded. Returns whether the archive was deleted.
    pub fn after_extract(&self, library_id: i64, folder: &str, delete: bool) -> Result<bool> {
        let conn = self.db.conn()?;
        conn.execute(
            "UPDATE library_files SET extracted_to = ?2, extracted_missing_at = NULL WHERE id = ?1",
            params![library_id, folder],
        )?;
        if !delete || !std::path::Path::new(folder).is_dir() {
            return Ok(false);
        }
        let row: Option<(String, String, String, String, String)> = conn
            .query_row(
                "SELECT site, service, creator_id, post_id, dest FROM library_files WHERE id = ?1",
                [library_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((site, service, creator_id, post_id, dest)) = row else {
            return Ok(false);
        };
        if !std::path::Path::new(&dest).is_file() {
            return Ok(false);
        }
        for vol in crate::extract::volumes(std::path::Path::new(&dest)) {
            let v = vol.to_string_lossy().into_owned();
            let shared: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM library_files WHERE dest=?1 AND NOT
                    (site=?2 AND service=?3 AND creator_id=?4 AND post_id=?5))",
                params![v,site,service,creator_id,post_id], |r| r.get(0),
            )?;
            if shared { continue; }
            match std::fs::remove_file(&vol) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    log::warn!("could not delete extracted archive {v}: {e}");
                    continue;
                }
            }
            conn.execute(
                "UPDATE library_files SET dest = ?6, size = NULL, extracted_to = ?6, extracted_missing_at = NULL
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4 AND dest = ?5",
                params![site, service, creator_id, post_id, v, folder],
            )?;
            log::info!("deleted {v} after extracting it to {folder}");
        }
        Ok(true)
    }

    /// Archive name -> the password that opened it, for a post's archives.
    pub fn archive_passwords_of_post(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> std::collections::BTreeMap<String, String> {
        let Ok(conn) = self.db.conn() else {
            return Default::default();
        };
        conn.prepare(
            "SELECT l.name, a.password FROM archive_passwords a JOIN library_files l ON l.id = a.archive_id
             WHERE l.site = ?1 AND l.service = ?2 AND l.creator_id = ?3 AND l.post_id = ?4",
        )
        .and_then(|mut st| {
            st.query_map(params![site.as_str(), service, creator_id, post_id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect()
        })
        .unwrap_or_default()
    }

    /// Keep the password that opened an archive: in the database, and in
    /// the post.json next to it (when there is one).
    pub fn remember_archive_password(&self, library_id: i64, password: &str) -> Result<()> {
        let conn = self.db.conn()?;
        conn.execute(
            "INSERT OR REPLACE INTO archive_passwords (archive_id, password, found_at) VALUES (?1, ?2, ?3)",
            params![library_id, password, now()],
        )?;
        let row: Option<(String, String, String)> = conn
            .query_row(
                "SELECT dest, name, post_id FROM library_files WHERE id = ?1",
                [library_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((dest, name, post_id)) = row else {
            return Ok(());
        };
        let Some(dir) = std::path::Path::new(&dest).parent() else {
            return Ok(());
        };
        for file in [
            "post.json".to_string(),
            format!("{}.json", paths::sanitize(&post_id)),
        ] {
            let path = dir.join(file);
            let Ok(body) = std::fs::read(&path) else {
                continue;
            };
            let Ok(mut v) = serde_json::from_slice::<serde_json::Value>(&body) else {
                continue;
            };
            if v.get("id")
                .and_then(|x| x.as_str())
                .is_some_and(|id| id != post_id)
            {
                continue;
            }
            let Some(obj) = v.as_object_mut() else {
                continue;
            };
            let pws = obj
                .entry("passwords")
                .or_insert_with(|| serde_json::json!([]));
            if let Some(a) = pws.as_array_mut() {
                if !a.iter().any(|x| x.as_str() == Some(password)) {
                    a.push(password.into());
                }
            }
            let map = obj
                .entry("archivePasswords")
                .or_insert_with(|| serde_json::json!({}));
            if let Some(m) = map.as_object_mut() {
                m.insert(name.clone(), password.into());
            }
            write_post_metadata(&path, &v)?;
            break;
        }
        Ok(())
    }

    pub fn post_passwords_for_file(&self, library_id: i64) -> Result<Vec<String>> {
        let conn = self.db.conn()?;
        let key: Option<(String, String, String, String, String)> = conn
            .query_row(
                "SELECT site, service, creator_id, post_id, dest FROM library_files WHERE id = ?1",
                [library_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((site, service, creator_id, post_id, dest)) = key else {
            return Ok(vec![]);
        };
        let mut found = Vec::new();
        let mut add = |pws: Vec<String>| {
            for pw in pws {
                if !found.contains(&pw) {
                    found.push(pw);
                }
            }
        };
        if let Ok(site) = SiteId::parse(&site) {
            // What opened this post's other archives: often the same.
            add(self
                .archive_passwords_of_post(site, &service, &creator_id, &post_id)
                .into_values()
                .collect());
            if let Some(p) = Self::cached_post_on(&conn, site, &service, &creator_id, &post_id)? {
                let names: Vec<String> = p.files.iter().map(|f| f.name.clone()).collect();
                add(crate::passwords::find(p.html.as_deref(), &p.text, &names));
                add(p.passwords);
            }
        }
        // The post.json written next to the files, as a backup for posts
        // the database no longer has.
        add(passwords_from_metadata(
            std::path::Path::new(&dest),
            &post_id,
        ));
        Ok(found)
    }

    /// The site's own icon, from the `<link rel="icon">` on its home page
    /// (each site keeps it somewhere else, and the name can change).
    /// Remembered for a week, and until the site's address changes.
    pub async fn site_icon(&self, site: SiteId) -> Result<Option<String>> {
        let base = self.http.base(site);
        let key = format!("siteicon.{}", site.as_str());
        if let Some(v) = self.db.get_setting(&key)? {
            let mut parts = v.splitn(3, '|');
            if let (Some(b), Some(t), Some(u)) = (parts.next(), parts.next(), parts.next()) {
                if b == base && t.parse::<i64>().is_ok_and(|t| now() - t < 7 * 86_400) {
                    return Ok((!u.is_empty()).then(|| u.to_string()));
                }
            }
        }
        static LINK: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r#"(?is)<link\b[^>]*>"#).unwrap());
        static HREF: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r#"(?i)href\s*=\s*["']([^"']+)["']"#).unwrap()
        });
        let req = self.http.client().get(format!("{base}/"));
        let page = self.http.send(req).await?.text().await?;
        let found = LINK
            .find_iter(&page)
            .map(|m| m.as_str())
            .filter(|l| {
                let l = l.to_ascii_lowercase();
                l.contains("rel=\"icon\"")
                    || l.contains("rel=\"shortcut icon\"")
                    || l.contains("rel='icon'")
            })
            .find_map(|l| HREF.captures(l).map(|c| c[1].to_string()))
            .map(|h| {
                if h.starts_with("http") {
                    h
                } else if let Some(rest) = h.strip_prefix("//") {
                    format!("https://{rest}")
                } else {
                    format!("{base}/{}", h.trim_start_matches('/'))
                }
            });
        self.db.set_setting(
            &key,
            &format!("{base}|{}|{}", now(), found.as_deref().unwrap_or("")),
        )?;
        Ok(found)
    }

    /// A picture for an external file that has no thumbnail on the site
    /// (MEGA keeps one for most images and videos, RedGifs a poster frame), as a data: URL. Cached
    /// on disk, and so is "there's none" (for a day).
    pub async fn external_picture(&self, link: &str) -> Result<Option<String>> {
        use crate::external::Host;
        use base64::Engine;
        use sha2::Digest;
        let host = crate::external::detect(link);
        if !matches!(host, Some(Host::Mega | Host::Redgifs)) {
            return Ok(None);
        }
        let dir = self.dirs.thumbs.join("external");
        let key = hex::encode(sha2::Sha256::digest(link.as_bytes()))[..32].to_string();
        let (pic, none) = (
            dir.join(format!("{key}.jpg")),
            dir.join(format!("{key}.none")),
        );
        let as_url = |b: &[u8]| {
            format!(
                "data:image/jpeg;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(b)
            )
        };
        if let Ok(b) = std::fs::read(&pic) {
            return Ok(Some(as_url(&b)));
        }
        let fresh = |p: &std::path::Path| {
            std::fs::metadata(p)
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|e| e.as_secs() < 86_400))
        };
        if fresh(&none) {
            return Ok(None);
        }
        std::fs::create_dir_all(&dir)?;
        let got = if host == Some(Host::Redgifs) {
            crate::external::redgifs_picture(&self.http, link).await
        } else {
            crate::external::mega_picture(&self.http, link).await
        };
        match got {
            Ok(Some(b)) => {
                std::fs::write(&pic, &b)?;
                Ok(Some(as_url(&b)))
            }
            Ok(None) => {
                std::fs::write(&none, b"")?;
                Ok(None)
            }
            Err(e) => {
                log::info!("{link}: no picture ({e})");
                std::fs::write(&none, b"")?;
                Ok(None)
            }
        }
    }

    /// The files behind an external link, cached (a week; failures 6 hours).
    async fn external_files(
        &self,
        link: &str,
        passwords: &[String],
        progress: &(dyn Fn(crate::external::ListingProgress) + Sync),
    ) -> Result<Vec<crate::external::ExtFile>> {
        // Without a Premium token, a Gofile link's files are the ones the
        // user downloaded in its window; Gofile's API isn't asked.
        if self.http.host_session(crate::external::GOFILE).is_none() {
            let caught = crate::gofile_browser::files_for(&*self.db.conn()?, link);
            if !caught.is_empty() {
                return Ok(caught);
            }
        }
        let cached: Option<(Option<String>, Option<String>, i64)> = self
            .db
            .conn()?
            .query_row(
                "SELECT files, error, fetched_at FROM external_links WHERE link = ?1",
                [link],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((files, error, at)) = cached {
            let age = now() - at;
            match (files, error) {
                (Some(f), _) if age < 7 * 24 * 3600 => {
                    return Ok(serde_json::from_str(&f).unwrap_or_default())
                }
                (_, Some(e)) => {
                    // A password can be added or corrected in the post; don't keep
                    // a cached failure for six hours. Stay polite to the provider.
                    let ttl = if e == SLOW_HOST || crate::locked_links::password_failure(&e).is_some() {
                        300
                    } else {
                        6 * 3600
                    };
                    if age < ttl {
                        return Err(Error::other(e));
                    }
                }
                _ => {}
            }
        }
        let result = crate::external::list_with_progress(&self.http, link, passwords, progress).await;
        // A host asking to slow down says nothing about the link: not kept.
        if matches!(result, Err(Error::SourceLimit { .. })) {
            return result;
        }
        let (files, error) = match &result {
            Ok(f) => (Some(serde_json::to_string(f)?), None),
            Err(e) => (None, Some(e.to_string())),
        };
        self.db.conn()?.execute(
            "INSERT OR REPLACE INTO external_links (link, files, error, fetched_at) VALUES (?1, ?2, ?3, ?4)",
            params![link, files, error, now()],
        )?;
        result
    }

    pub(crate) fn required_external_links(post: &Post, settings: &Settings) -> Vec<String> {
        if !settings.download_external_links {
            return Vec::new();
        }
        let mut links = crate::external::post_links(post);
        if links.is_empty() {
            return links;
        }
        let represented: HashSet<_> = post
            .files
            .iter()
            .flat_map(|f| {
                std::iter::once(f.url.as_str()).chain(f.alternates.iter().map(|a| a.url.as_str()))
            })
            .filter_map(crate::external::canonical)
            .collect();
        links.retain(|url| {
            !represented.contains(url)
                && !settings
                    .disabled_sources
                    .contains(&crate::sources::source_of(url, post.site.as_str()))
        });
        links
    }

    /// One required share can be missing even though its preview attachment
    /// is available. An untried link prevents a "complete" badge, but does
    /// not make a better version unavailable until there is a lookup result.
    pub(crate) fn external_attachments_on(
        conn: &crate::db::Conn,
        post: &Post,
        settings: &Settings,
    ) -> Result<ExternalAttachments> {
        let mut out = ExternalAttachments::default();
        let links = Self::required_external_links(post, settings);
        if links.is_empty() {
            return Ok(out);
        }
        let mut st =
            conn.prepare_cached("SELECT files, error FROM external_links WHERE link = ?1")?;
        for link in links {
            let listing: Option<(Option<String>, Option<String>)> = st
                .query_row([&link], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            // Files downloaded in the link's Gofile window count as listed.
            let caught = crate::gofile_browser::files_for(conn, &link);
            if !caught.is_empty() {
                if let Some((Some(json), _)) = &listing {
                    out.files.extend(
                        serde_json::from_str::<Vec<crate::external::ExtFile>>(json).unwrap_or_default(),
                    );
                }
                out.files.extend(caught);
                continue;
            }
            match listing {
                Some((Some(json), _)) => {
                    let files: Vec<crate::external::ExtFile> =
                        serde_json::from_str(&json).unwrap_or_default();
                    if files.is_empty() {
                        out.missing += 1;
                        out.unavailable = true;
                    }
                    out.files.extend(files);
                }
                Some((None, err)) => {
                    out.missing += 1;
                    out.unavailable |= err.is_some();
                }
                None => out.missing += 1,
            }
        }
        Ok(out)
    }

    /// Download state for a batch of posts (for badges in grids). Based on the
    /// library (files actually on disk), not on the download queue, so it
    /// survives clearing the queue and restarts.
    pub fn post_download_states(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_ids: &[String],
    ) -> Result<Vec<PostDownloadState>> {
        self.post_download_states_on(&self.db.conn()?, site, service, creator_id, post_ids)
    }

    pub fn post_download_states_on(
        &self,
        conn: &crate::db::Conn,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_ids: &[String],
    ) -> Result<Vec<PostDownloadState>> {
        let mut own = self.own_post_states(conn, site, service, creator_id, post_ids)?;
        // Posts with nothing here: the same post (same platform post ID)
        // downloaded or queued from another site counts.
        let mut others = conn.prepare_cached(
            "SELECT DISTINCT site, creator_id FROM library_posts
             WHERE post_id = ?1 AND service = ?2 AND site != ?3",
        )?;
        let rank = |s: &str| match s {
            "complete" => 5,
            "lowq" => 4,
            "partial" => 3,
            "queued" => 2,
            _ => 1,
        };
        for pid in post_ids {
            let mine = own.iter().position(|o| &o.post_id == pid);
            if mine.is_some_and(|i| own[i].done > 0 || own[i].queued > 0) {
                continue;
            }
            let found: Vec<(String, String)> = others
                .query_map(params![pid, service, site.as_str()], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<std::result::Result<_, _>>()?;
            let mut best: Option<PostDownloadState> = None;
            for (osite, ocreator) in found {
                let Ok(osite) = SiteId::parse(&osite) else {
                    continue;
                };
                if let Some(mut st) = self
                    .own_post_states(conn, osite, service, &ocreator, std::slice::from_ref(pid))?
                    .pop()
                {
                    if st.done == 0 && st.queued == 0 {
                        continue;
                    }
                    st.via = Some(osite);
                    if best.as_ref().is_none_or(|b| rank(st.state) > rank(b.state)) {
                        best = Some(st);
                    }
                }
            }
            if let Some(b) = best {
                match mine {
                    Some(i) => own[i] = b,
                    None => own.push(b),
                }
            }
        }
        Ok(own)
    }

    /// Download states from this site's own downloads and library.
    fn own_post_states(
        &self,
        conn: &crate::db::Conn,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_ids: &[String],
    ) -> Result<Vec<PostDownloadState>> {
        let mut count_st = conn.prepare_cached(
            "SELECT file_count FROM library_posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
        )?;
        let mut queue_st = conn.prepare_cached(
            "SELECT COUNT(*), SUM(status IN ('queued', 'active', 'paused')), SUM(status = 'failed') FROM downloads
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4 AND revision IS NULL",
        )?;
        let mut out = Vec::new();
        for pid in post_ids {
            let key = params![site.as_str(), service, creator_id, pid];
            let file_count: Option<i64> = count_st.query_row(key, |r| r.get(0)).optional()?;
            let mut local = self.library_for_post(conn, site, service, creator_id, pid)?;
            // Files of earlier versions are extras, not part of the post.
            local.retain(|l| l.revision.is_none());
            let full = local.iter().filter(|l| l.quality.is_none()).count() as i64;
            let full_urls: HashSet<&str> = local
                .iter()
                .filter(|l| l.quality.is_none())
                .map(|l| l.url.as_str())
                .collect();
            // Lower-quality stand-ins for files whose original isn't on disk.
            let lowq = local
                .iter()
                .filter(|l| {
                    l.quality.is_some()
                        && !l
                            .original_url
                            .as_deref()
                            .is_some_and(|u| full_urls.contains(u))
                })
                .count() as i64;
            let on_disk = full + lowq;
            let (rows, queued, failed): (i64, Option<i64>, Option<i64>) =
                queue_st.query_row(key, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let (queued, failed) = (queued.unwrap_or(0), failed.unwrap_or(0));
            let total = file_count.unwrap_or(rows).max(on_disk);
            if total == 0 && on_disk == 0 && rows == 0 {
                continue;
            }
            let state = if total > 0 && full >= total {
                "complete"
            } else if total > 0 && on_disk >= total && lowq > 0 {
                "lowq"
            } else if on_disk > 0 {
                "partial"
            } else if queued > 0 {
                "queued"
            } else {
                "none"
            };
            out.push(PostDownloadState {
                post_id: pid.clone(),
                total,
                done: on_disk.min(total),
                lowq,
                queued,
                failed,
                state,
                via: None,
                cover_video: local
                    .iter()
                    .find(|l| {
                        crate::sites::MediaKind::from_name(&l.name)
                            == crate::sites::MediaKind::Video
                    })
                    .map(|l| l.id),
            });
        }
        Ok(out)
    }

    /// Library files of a post that are on disk (by the library's record).
    fn library_for_post(
        &self,
        conn: &crate::db::Conn,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Result<Vec<LocalFile>> {
        let mut st = conn.prepare_cached(
            "SELECT id, url, name, dest, size, sha256, quality, original_url, extracted_to, revision, missing_at IS NULL
             FROM library_files
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4 ORDER BY quality IS NOT NULL, id",
        )?;
        let rows = st.query_map(params![site.as_str(), service, creator_id, post_id], |r| {
            Ok((r.get::<_, bool>(10)?, LocalFile {
                id: r.get(0)?,
                url: r.get(1)?,
                name: r.get(2)?,
                dest: r.get(3)?,
                size: r.get(4)?,
                sha256: r.get(5)?,
                quality: r.get(6)?,
                original_url: r.get(7)?,
                extracted_to: r.get(8)?,
                revision: r.get(9)?,
                in_hydrus: false,
                hydrus_only: false,
                hydrus_note: None,
                unreachable: false,
                via: None,
            }))
        })?;
        let clients = self.settings().hydrus.clients;
        let mut out = Vec::new();
        for f in rows {
            // The library says whether it's on disk: the folder isn't read
            // (slow on a NAS, and a busy drive isn't a missing file).
            let (on_disk, mut f) = f?;
            if let Some(name) = crate::boorus::resolved_saved_name(post_id, &f.name, &f.dest) {
                f.name = name;
            }
            f.hydrus_note = crate::hydrus_push::note_for_on(conn, f.id);
            if on_disk {
                f.in_hydrus = f.sha256.as_deref().is_some_and(|h| {
                    crate::hydrus_store::known_in_hydrus_on(conn, &clients, h)
                        || (f.extracted_to.is_some()
                            && crate::hydrus_push::archive_in_any_client_on(conn, &clients, h))
                });
                out.push(f);
            } else if f
                .sha256
                .as_deref()
                .is_some_and(|h| crate::hydrus_push::archive_in_any_client_on(conn, &clients, h))
            {
                // An archive not downloaded (or deleted) because Hydrus
                // has every image and video in it.
                f.in_hydrus = true;
                f.hydrus_only = true;
                out.push(f);
            } else if let Some(copy) = f
                .sha256
                .as_deref()
                .and_then(|h| crate::hydrus_store::hydrus_copy_on(conn, &clients, h))
            {
                // Not in the download folder any more, but Hydrus has it:
                // still downloaded, played from Hydrus's storage when its
                // folder can be reached.
                f.unreachable = copy.is_none()
                    && f.sha256.as_deref().is_none_or(|h|
                        crate::hydrus_store::api_source_for_hash_on(self, conn, h).is_none());
                if let Some(path) = copy {
                    f.dest = path;
                }
                f.in_hydrus = true;
                f.hydrus_only = true;
                out.push(f);
            }
        }
        Ok(out)
    }

    /// Downloaded files of a post that are still on disk.
    pub fn local_files(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Result<Vec<LocalFile>> {
        let conn = self.db.conn()?;
        let mut out = self.library_for_post(&conn, site, service, creator_id, post_id)?;
        // The same post (same platform post ID) downloaded through another
        // site: its files are this post's files too, played from disk.
        let mut others = conn.prepare_cached(
            "SELECT DISTINCT site, creator_id FROM library_files
             WHERE service = ?1 AND post_id = ?2 AND site != ?3",
        )?;
        let found: Vec<(String, String)> = others
            .query_map(params![service, post_id, site.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let mut found: Vec<(SiteId, String)> = found
            .into_iter()
            .filter_map(|(s, c)| SiteId::parse(&s).ok().map(|s| (s, c)))
            .collect();
        // In the order of the sites in Settings.
        let order = self.site_order();
        found.sort_by_key(|(s, _)| order.iter().position(|o| o == s).unwrap_or(usize::MAX));
        for (osite, ocreator) in found {
            for mut f in self.library_for_post(&conn, osite, service, &ocreator, post_id)? {
                let dup = out.iter().any(|o| {
                    o.url == f.url
                        || (o.sha256.is_some()
                            && o.sha256.as_deref().map(str::to_ascii_lowercase)
                                == f.sha256.as_deref().map(str::to_ascii_lowercase))
                });
                if !dup {
                    f.via = Some(osite);
                    out.push(f);
                }
            }
        }
        Ok(out)
    }

    /// Keep every post's independent metadata and point at the first
    /// verified copy, without moving or renaming that copy.
    pub fn record_duplicate(&self, download_id: i64, existing: &str) -> Result<()> {
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        let meta = std::fs::symlink_metadata(existing)?;
        if !meta.is_file() { return Err(Error::other("The shared file is no longer available")); }
        let size = meta.len() as i64;
        let shown = std::path::Path::new(existing).file_name()
            .map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| existing.to_string());
        let (post_id, saved_name): (String, String) = tx.query_row(
            "SELECT post_id, name FROM downloads WHERE id = ?1",
            [download_id], |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let corrected_name = crate::boorus::resolved_saved_name(&post_id, &saved_name, existing);
        tx.execute(
            "UPDATE downloads SET status='done', error=?2, total_bytes=?3, done_bytes=?3,
                updated_at=?4, name=COALESCE(?5,name) WHERE id=?1",
            params![download_id, format!("Same file as “{shown}”, already downloaded; linked to it, not kept twice."),
                size, now(), corrected_name.as_deref()],
        )?;
        tx.execute(
            "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, sha256, size,
                completed_at, md5, uploaded, quality, original_url, revision)
             SELECT site, service, creator_id, post_id, url, ?2, name, sha256, ?3, ?4,
                md5, uploaded, quality, original_url, revision FROM downloads WHERE id=?1
             ON CONFLICT(site, service, creator_id, post_id, url) DO UPDATE SET
                dest=excluded.dest, sha256=excluded.sha256, size=excluded.size, completed_at=excluded.completed_at,
                md5=excluded.md5, uploaded=excluded.uploaded, quality=excluded.quality,
                original_url=excluded.original_url, revision=excluded.revision,
                missing_at=NULL, checked_at=excluded.completed_at, name=excluded.name,
                width=CASE WHEN library_files.dest!=excluded.dest THEN NULL ELSE width END,
                height=CASE WHEN library_files.dest!=excluded.dest THEN NULL ELSE height END,
                duration_ms=CASE WHEN library_files.dest!=excluded.dest THEN NULL ELSE duration_ms END",
            params![download_id, existing, size, now()],
        )?;
        tx.commit()?;
        Self::retire_lower_quality(&conn, download_id)?;
        self.hydrus.push_wake.notify_one();
        Ok(())
    }

    /// Files of a post that won't be downloaded: lower resolutions of the
    /// same video (setting), preview GIFs and RedGifs copies (per creator).
    pub fn skip_list(&self, post: &Post) -> Vec<crate::variants::SkippedFile> {
        let prefs = self
            .creator_prefs(post.site, &post.service, &post.creator_id)
            .unwrap_or_default();
        let mut out = crate::variants::skipped(
            &post.files,
            self.settings().skip_lower_resolutions,
            prefs.skip_preview_gifs,
        );
        // A video of the post failed for good: its preview GIFs are the
        // fallback (downloaded as lower-quality stand-ins).
        if out.iter().any(|x| x.reason.starts_with(PREVIEW_GIF)) && !self.failed_videos(post).is_empty() {
            out.retain(|x| !x.reason.starts_with(PREVIEW_GIF));
        }
        if self.settings().skip_lower_resolutions {
            for x in self.smaller_copies(post) {
                if !out.iter().any(|y| y.url == x.url) {
                    out.push(x);
                }
            }
        }
        if prefs.skip_redgifs_copies {
            for url in self.redgifs_copies(post) {
                if !out.iter().any(|x| x.url == url) {
                    out.push(crate::variants::SkippedFile {
                        url,
                        reason: REDGIFS_COPY.into(),
                        twin: None,
                    });
                }
            }
        }
        let off = self.settings().disabled_sources;
        if !off.is_empty() {
            for f in &post.files {
                let src = crate::sources::source_of(&f.url, post.site.as_str());
                if off.contains(&src) && !out.iter().any(|x| x.url == f.url) {
                    out.push(crate::variants::SkippedFile {
                        url: f.url.clone(),
                        reason: crate::sources::SOURCE_OFF.into(),
                        twin: None,
                    });
                }
            }
        }
        for x in self.lower_version_skips(post) {
            if !out.iter().any(|y| y.url == x.url) {
                out.push(x);
            }
        }
        let rules = self.file_rules_of(post);
        let (mut ruled, kept) = (rules.skip, rules.keep);
        // A skipped version whose twin failed for good downloads instead.
        if rules.pairs.iter().any(|x| x.skipped) {
            let failed = self.failed_urls(post);
            if !failed.is_empty() {
                ruled.retain(|x| {
                    !rules.pairs.iter().any(|p| {
                        p.skipped && p.url == x.url && twin_lost(post, &p.twin, &failed)
                    })
                });
            }
        }
        // Keep lines win over the built-in skips.
        out.retain(|x| {
            !kept.contains(&x.url)
                || !(x.reason.starts_with(PREVIEW_GIF)
                    || x.reason == REDGIFS_COPY
                    || x.reason.starts_with("Lower resolution")
                    || x.reason.starts_with(SMALLER_COPY))
        });
        for x in ruled {
            if !out.iter().any(|y| y.url == x.url) {
                out.push(x);
            }
        }
        if let Ok(deleted) = self.deleted_in_post(post) {
            for f in &post.files {
                let sha = f
                    .sha256
                    .clone()
                    .or_else(|| crate::download::sha_in_path(&f.url));
            // A merged post's exact attachment URL may belong to another mirror.
            let gone = deleted.iter().any(|(_, url, h)| *url == f.url || (h.is_some() && *h == sha));
                if gone && !out.iter().any(|x| x.url == f.url) {
                    out.push(crate::variants::SkippedFile {
                        url: f.url.clone(),
                        reason: "deleted by you".into(),
                        twin: None,
                    });
                }
            }
        }
        // Blocked by hand: the whole post, or files by hash (anywhere).
        let post_blocked = self.post_blocked(&post.service, &post.id);
        let shas: Vec<String> = post
            .files
            .iter()
            .filter_map(|f| f.sha256.clone().or_else(|| crate::download::sha_in_path(&f.url)))
            .collect();
        let blocked = if post_blocked { Default::default() } else { self.blocked_of(&shas) };
        for f in &post.files {
            let reason = if post_blocked {
                crate::blocks::BLOCKED_POST
            } else if f
                .sha256
                .clone()
                .or_else(|| crate::download::sha_in_path(&f.url))
                .is_some_and(|h| blocked.contains(&h.to_ascii_lowercase()))
            {
                crate::blocks::BLOCKED_FILE
            } else {
                continue;
            };
            out.retain(|x| x.url != f.url || x.reason == "deleted by you");
            if !out.iter().any(|x| x.url == f.url) {
                out.push(crate::variants::SkippedFile {
                    url: f.url.clone(),
                    reason: reason.into(),
                    twin: None,
                });
            }
        }
        out
    }

    /// RedGifs videos of a post that also has a video somewhere else (a
    /// file host or the site), unless one of those other videos failed to
    /// download for good: then the RedGifs copies are the backup.
    pub(crate) fn redgifs_copies(&self, post: &Post) -> Vec<String> {
        use crate::external::{detect, Host};
        let is_video = |f: &&MediaFile| f.kind == MediaKind::Video;
        let rg: Vec<&MediaFile> = post
            .files
            .iter()
            .filter(is_video)
            .filter(|f| detect(&f.url) == Some(Host::Redgifs))
            .collect();
        let others: Vec<&MediaFile> = post
            .files
            .iter()
            .filter(is_video)
            .filter(|f| detect(&f.url) != Some(Host::Redgifs))
            .collect();
        if rg.is_empty() || others.is_empty() {
            return Vec::new();
        }
        let failed = self.failed_urls(post);
        if others.iter().any(|f| failed.contains(&f.url)) {
            return Vec::new();
        }
        rg.into_iter().map(|f| f.url.clone()).collect()
    }

    /// After "skip RedGifs copies" changed: drop queued RedGifs copies (when
    /// switched on) and recount downloaded posts.
    fn recount_redgifs_posts(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        on: bool,
    ) -> Result<()> {
        if on {
            let conn = self.db.conn()?;
            let rows: Vec<(i64, String, String)> = conn
                .prepare(
                    "SELECT id, post_id, url FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3
                       AND status IN ('queued', 'paused', 'failed') AND url LIKE '%redgifs.com/%'",
                )?
                .query_map(params![site.as_str(), service, creator_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<std::result::Result<_, _>>()?;
            let mut found = Vec::new();
            for (id, post_id, url) in rows {
                let Some(p) = Self::cached_post_on(&conn, site, service, creator_id, &post_id)?
                else {
                    continue;
                };
                found.push((id, url, self.with_cached_extras(&conn, p)));
            }
            // redgifs_copies takes a connection of its own.
            drop(conn);
            let gone: Vec<i64> = found
                .into_iter()
                .filter(|(_, url, p)| self.redgifs_copies(p).contains(url))
                .map(|(id, _, _)| id)
                .collect();
            if !gone.is_empty() {
                let conn = self.db.conn()?;
                for id in gone {
                    conn.execute("DELETE FROM downloads WHERE id = ?1", [id])?;
                }
            }
            let _ = self.app.emit("downloads-changed", ());
        }
        self.recount_group_posts(&[(site, creator_id.to_string())], service)
    }

    /// A video of the post failed for good: queue the RedGifs copies that
    /// were left out because of it (creators who post both).
    pub fn queue_redgifs_backup(
        &self,
        site: &str,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Result<usize> {
        let Ok(site) = SiteId::parse(site) else {
            return Ok(0);
        };
        if !self
            .creator_prefs(site, service, creator_id)?
            .skip_redgifs_copies
        {
            return Ok(0);
        }
        let conn = self.db.conn()?;
        let Some(p) = Self::cached_post_on(&conn, site, service, creator_id, post_id)? else {
            return Ok(0);
        };
        let p = self.with_cached_extras(&conn, p);
        let creator_name: String = conn
            .query_row(
                "SELECT creator_name FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3
                   AND post_id = ?4 LIMIT 1",
                params![site.as_str(), service, creator_id, post_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_else(|| creator_id.to_string());
        drop(conn);
        // Not skipped any more now that the other copy failed.
        let rg: Vec<String> = p
            .files
            .iter()
            .filter(|f| crate::external::detect(&f.url) == Some(crate::external::Host::Redgifs))
            .map(|f| f.url.clone())
            .collect();
        if rg.is_empty() || !self.redgifs_copies(&p).is_empty() {
            return Ok(0);
        }
        let n = self.enqueue_post_files(&p, &creator_name, 0, Some(&rg))?;
        if n > 0 {
            log::info!("post {post_id}: a video failed to download; queued {n} RedGifs copy/copies instead");
        }
        Ok(n)
    }

    /// URLs of the post's downloads that failed for good.
    /// Images in a linked folder (MEGA, Drive…) with the same name as one
    /// uploaded to the post itself, but smaller: thumbnails or previews of
    /// it. Not when the linked one is known to be at least as large, and not
    /// once the post's own file failed for good (then it's the fallback).
    fn smaller_copies(&self, post: &Post) -> Vec<crate::variants::SkippedFile> {
        let own: Vec<&MediaFile> = post
            .files
            .iter()
            .filter(|f| f.kind == MediaKind::Image && crate::external::detect(&f.url).is_none())
            .collect();
        let linked: Vec<&MediaFile> = post
            .files
            .iter()
            .filter(|f| f.kind == MediaKind::Image && crate::external::detect(&f.url).is_some())
            .collect();
        if own.is_empty() || linked.is_empty() {
            return Vec::new();
        }
        let same = |a: &MediaFile, b: &MediaFile| a.name.trim().eq_ignore_ascii_case(b.name.trim());
        if !linked.iter().any(|l| own.iter().any(|o| same(l, o))) {
            return Vec::new();
        }
        // The post's own files' sizes: the site's, else the downloaded file's.
        let local = self
            .db
            .conn()
            .ok()
            .and_then(|conn| self.library_for_post(&conn, post.site, &post.service, &post.creator_id, &post.id).ok())
            .unwrap_or_default();
        let size_of = |f: &MediaFile| {
            f.size.or_else(|| {
                local
                    .iter()
                    .filter(|l| l.quality.is_none())
                    .find(|l| l.url == f.url || (f.sha256.is_some() && l.sha256.as_deref().map(str::to_ascii_lowercase) == f.sha256.clone()))
                    .and_then(|l| l.size)
            })
        };
        let failed = self.failed_urls(post);
        let mut out = Vec::new();
        for l in linked {
            let Some(o) = own.iter().find(|o| same(l, o)) else { continue };
            if failed.contains(&o.url) {
                continue;
            }
            if let (Some(a), Some(b)) = (l.size, size_of(o)) {
                if a >= b {
                    continue;
                }
            }
            out.push(crate::variants::SkippedFile {
                url: l.url.clone(),
                reason: format!("{SMALLER_COPY} of “{}” uploaded to the post (downloaded if that one fails)", o.name),
                twin: None,
            });
        }
        out
    }

    fn failed_urls(&self, post: &Post) -> Vec<String> {
        self.db
            .conn()
            .and_then(|conn| {
                let mut st = conn.prepare_cached(
                    "SELECT url FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3
                       AND post_id = ?4 AND status = 'failed'",
                )?;
                let rows = st
                    .query_map(
                        params![post.site.as_str(), post.service, post.creator_id, post.id],
                        |r| r.get(0),
                    )?
                    .collect::<std::result::Result<_, _>>()?;
                Ok(rows)
            })
            .unwrap_or_default()
    }

    /// A file failed for good: queue the other versions of it that a twin
    /// line skipped, as stand-ins (labelled with their word, replaced if
    /// the original comes through later).
    pub fn queue_twin_backup(
        &self,
        site: &str,
        service: &str,
        creator_id: &str,
        post_id: &str,
        failed_url: &str,
    ) -> Result<usize> {
        let Ok(site) = SiteId::parse(site) else {
            return Ok(0);
        };
        let conn = self.db.conn()?;
        let Some(p) = Self::cached_post_on(&conn, site, service, creator_id, post_id)? else {
            return Ok(0);
        };
        let p = self.with_cached_extras(&conn, p);
        drop(conn);
        if !twin_lost(&p, failed_url, &self.failed_urls(&p)) {
            return Ok(0); // another copy of it (another host) is still on its way
        }
        let twins: Vec<(String, String)> = self
            .file_rules_of(&p)
            .pairs
            .into_iter()
            .filter(|x| x.skipped && x.twin == failed_url)
            .map(|x| (x.url, x.word))
            .collect();
        if twins.is_empty() {
            return Ok(0);
        }
        let conn = self.db.conn()?;
        let creator_name: String = conn
            .query_row(
                "SELECT creator_name FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3
                   AND post_id = ?4 LIMIT 1",
                params![site.as_str(), service, creator_id, post_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_else(|| creator_id.to_string());
        drop(conn);
        let urls: Vec<String> = twins.iter().map(|t| t.0.clone()).collect();
        let n = self.enqueue_post_files(&p, &creator_name, 0, Some(&urls))?;
        let conn = self.db.conn()?;
        for (url, word) in &twins {
            conn.execute(
                "UPDATE downloads SET quality = ?6, original_url = ?7
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4 AND url = ?5
                   AND quality IS NULL AND status != 'done'",
                params![site.as_str(), service, creator_id, post_id, url, word, failed_url],
            )?;
        }
        if n > 0 {
            log::info!("post {post_id}: a file failed to download; queued {n} other version(s) of it instead");
        }
        Ok(n)
    }

    /// Videos (not GIFs) of the post whose download failed for good.
    fn failed_videos(&self, post: &Post) -> Vec<String> {
        let videos: Vec<&MediaFile> = post
            .files
            .iter()
            .filter(|f| f.kind == MediaKind::Video && !f.name.to_ascii_lowercase().ends_with(".gif"))
            .collect();
        if videos.is_empty() {
            return vec![];
        }
        let failed = self.failed_urls(post);
        videos
            .into_iter()
            .filter(|f| failed.contains(&f.url))
            .map(|f| f.url.clone())
            .collect()
    }

    /// A video of the post failed for good: queue the preview GIFs left out
    /// because of it, as lower-quality stand-ins for that video.
    pub fn queue_gif_backup(
        &self,
        site: &str,
        service: &str,
        creator_id: &str,
        post_id: &str,
        failed_url: &str,
    ) -> Result<usize> {
        let Ok(site) = SiteId::parse(site) else {
            return Ok(0);
        };
        if !self.creator_prefs(site, service, creator_id)?.skip_preview_gifs {
            return Ok(0);
        }
        let conn = self.db.conn()?;
        let Some(p) = Self::cached_post_on(&conn, site, service, creator_id, post_id)? else {
            return Ok(0);
        };
        let p = self.with_cached_extras(&conn, p);
        let creator_name: String = conn
            .query_row(
                "SELECT creator_name FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3
                   AND post_id = ?4 LIMIT 1",
                params![site.as_str(), service, creator_id, post_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_else(|| creator_id.to_string());
        drop(conn);
        if !self.failed_videos(&p).iter().any(|u| u == failed_url) {
            return Ok(0);
        }
        let gifs: Vec<String> = crate::variants::skipped(&p.files, false, true)
            .into_iter()
            .map(|x| x.url)
            .collect();
        if gifs.is_empty() {
            return Ok(0);
        }
        let n = self.enqueue_post_files(&p, &creator_name, 0, Some(&gifs))?;
        let conn = self.db.conn()?;
        for g in &gifs {
            conn.execute(
                "UPDATE downloads SET quality = ?6, original_url = ?7
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4 AND url = ?5
                   AND quality IS NULL AND status != 'done'",
                params![site.as_str(), service, creator_id, post_id, g, GIF_STAND_IN, failed_url],
            )?;
        }
        if n > 0 {
            log::info!("post {post_id}: a video failed to download; queued {n} preview GIF(s) instead");
        }
        Ok(n)
    }

    /// (site, url, sha256) of files deleted from this post, on any site
    /// (the same platform post ID).
    fn deleted_in_post(&self, post: &Post) -> Result<Vec<(String, String, Option<String>)>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT site, url, sha256 FROM deleted_files WHERE post_id = ?1 AND service = ?2",
        )?;
        let rows = st
            .query_map(params![post.id, post.service], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    }

    /// Delete a downloaded file from disk and remember it, so no post or
    /// bulk download fetches it again.
    pub fn delete_library_file(&self, id: i64) -> Result<String> {
        self.delete_library_file_as(id, true, true, false)
    }

    pub fn delete_library_copy(&self, id: i64) -> Result<String> {
        self.delete_library_file_as(id, false, false, false)
    }

    pub fn delete_viewer_file(&self, id: i64) -> Result<String> {
        self.delete_library_file_as(id, true, true, true)
    }

    /// `by_user`: deleted by the user (goes to Hydrus's trash too, when
    /// that's on), not a smaller copy cleaned up.
    fn delete_library_file_as(&self, id: i64, by_user: bool, remember: bool, blacklist_hash: bool) -> Result<String> {
        if crate::activity::archive_busy(id) || crate::archives::split_leader(self, id).is_some_and(crate::activity::archive_busy) {
            return Err(crate::error::Error::other("Wait for the archive extraction to finish"));
        }
        let mut conn = self.db.conn()?;
        let tx = conn.write_transaction()?;
        type Row = (
            String,
            String,
            String,
            String,
            String,
            String,
            String,
            Option<String>,
        );
        let row: Option<Row> = tx
            .query_row(
                // A lower-quality copy ("[LQ 720p]") is the original's
                // stand-in: deleting it means not wanting that file. A GIF
                // or another version that stood in is a file of its own.
                "SELECT site, service, creator_id, post_id,
                        CASE WHEN ?2 AND dest LIKE '% [LQ %' THEN COALESCE(original_url, url) ELSE url END,
                        dest, name, sha256
                 FROM library_files WHERE id = ?1",
                params![id, remember],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                },
            )
            .optional()?;
        let Some((site, service, creator_id, post_id, url, dest, name, sha)) = row else {
            return Err(Error::NotFound);
        };
        let shared: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM library_files WHERE dest = ?1 AND NOT
               (site = ?2 AND service = ?3 AND creator_id = ?4 AND post_id = ?5
                AND (id = ?6 OR (?8 AND (url = ?7 OR COALESCE(original_url = ?7, 0))))))",
            params![dest, site, service, creator_id, post_id, id, url, remember],
            |r| r.get(0),
        )?;
        if !remember {
            let busy: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM downloads WHERE status='active'
                   AND (dest=?1 OR (site=?2 AND service=?3 AND creator_id=?4 AND post_id=?5 AND url=?6)))",
                params![dest, site, service, creator_id, post_id, url], |r| r.get(0),
            )?;
            if busy { return Err(Error::other("This file is downloading. Pause it before removing the saved copy.")); }
        }
        if !shared {
            match std::fs::remove_file(&dest) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::other(format!("could not delete {dest}: {e}"))),
            }
        }
        let sha = sha.or_else(|| crate::download::sha_in_path(&url));
        if remember {
            tx.execute(
                "INSERT OR REPLACE INTO deleted_files
                   (site, service, creator_id, post_id, url, name, sha256, deleted_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![site, service, creator_id, post_id, url, name, sha, now()],
            )?;
        }
        if let Some(h) = sha.as_deref().filter(|h| blacklist_hash && h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())) {
            let md5: Option<String> = tx.query_row("SELECT md5 FROM library_files WHERE id = ?1", [id], |r| r.get(0))?;
            tx.execute(
                "INSERT OR IGNORE INTO blocked_files (sha256,name,site,service,creator_id,post_id,url,source,added_at,md5)
                 VALUES (lower(?1),?2,?3,?4,?5,?6,?7,'you',?8,lower(?9))",
                params![h, name, site, service, creator_id, post_id, url, now(), md5],
            )?;
            tx.execute("DELETE FROM downloads WHERE sha256=?1 COLLATE NOCASE AND status IN ('queued','failed','paused')", [h])?;
        }
        // Every copy of it from this post (an LQ stand-in and its original).
        tx.execute(
            "DELETE FROM library_files WHERE site = ?1 AND service = ?2 AND creator_id = ?3
               AND post_id = ?4 AND (id = ?5 OR (?7 AND (url = ?6 OR original_url = ?6)))",
            params![site, service, creator_id, post_id, id, url, remember],
        )?;
        if remember {
            tx.execute(
                "DELETE FROM downloads WHERE (dest = ?1 AND NOT ?7)
                   OR (site = ?2 AND service = ?3 AND creator_id = ?4 AND post_id = ?5
                       AND (url = ?6 OR dest = ?1))",
                params![dest, site, service, creator_id, post_id, url, shared],
            )?;
            // The post is complete with one file fewer.
            tx.execute(
                "UPDATE library_posts SET file_count = MAX(0, file_count - 1)
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                params![site, service, creator_id, post_id],
            )?;
        } else {
            tx.execute(
                "DELETE FROM downloads WHERE site=?1 AND service=?2 AND creator_id=?3 AND post_id=?4
                   AND (url=?5 OR (dest=?6 AND NOT ?7)) AND status != 'active'",
                params![site, service, creator_id, post_id, url, dest, shared],
            )?;
        }
        let trash = if by_user && remember && !shared {
            match sha.as_ref() {
                Some(h) => !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM library_files WHERE sha256 IN (lower(?1), upper(?1)))",
                    [h], |r| r.get::<_, bool>(0),
                )?,
                None => false,
            }
        } else {
            false
        };
        tx.commit()?;
        drop(conn);
        if let Some(h) = sha.as_ref().filter(|_| trash) {
            self.queue_hydrus_trash(std::slice::from_ref(h));
        }
        log::info!("removed library entry for {dest} (shared file kept: {shared})");
        Ok(name)
    }

    /// Allow a file deleted by hand to be downloaded again.
    pub fn undelete_file(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
        url: &str,
    ) -> Result<()> {
        let conn = self.db.conn()?;
        // A file blocked by hand is allowed again everywhere.
        let sha: Option<String> = conn
            .query_row(
                "SELECT sha256 FROM deleted_files WHERE site = ?1 AND service = ?2 AND creator_id = ?3
                   AND post_id = ?4 AND url = ?5",
                params![site.as_str(), service, creator_id, post_id, url],
                |r| r.get(0),
            )
            .optional()?
            .flatten()
            .or_else(|| crate::download::sha_in_path(url));
        if let Some(h) = &sha {
            conn.execute("DELETE FROM blocked_files WHERE sha256 = ?1 COLLATE NOCASE", [h])?;
        }
        let mut n = conn.execute(
            "DELETE FROM deleted_files WHERE site = ?1 AND service = ?2 AND creator_id = ?3
               AND post_id = ?4 AND url = ?5",
            params![site.as_str(), service, creator_id, post_id, url],
        )?;
        if n == 0 {
            n = conn.execute("DELETE FROM deleted_files WHERE post_id = ?1 AND service = ?2 AND url = ?3",
                params![post_id, service, url])?;
        }
        // Also when it was deleted from the same post on another site.
        if n == 0 {
            if let Some(h) = crate::download::sha_in_path(url) {
                n = conn.execute(
                    "DELETE FROM deleted_files WHERE post_id = ?1 AND service = ?2 AND sha256 = ?3",
                    params![post_id, service, h],
                )?;
            }
        }
        if n == 0 {
            return Ok(());
        }
        conn.execute(
            "UPDATE library_posts SET file_count = file_count + 1
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
            params![site.as_str(), service, creator_id, post_id],
        )?;
        Ok(())
    }

    pub fn creator_prefs(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<CreatorPrefs> {
        Ok(self
            .db
            .conn()?
            .query_row(
                "SELECT skip_preview_gifs, CAST(COALESCE(skip_redgifs_copies, 0) AS INTEGER) FROM creator_prefs
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                params![site.as_str(), service, creator_id],
                |r| {
                    Ok(CreatorPrefs {
                        skip_preview_gifs: r.get(0)?,
                        skip_redgifs_copies: r.get(1)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    /// Save a creator's choices. Downloaded posts' file counts follow, so
    /// "downloaded" means everything that's still wanted.
    pub fn set_creator_prefs(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        prefs: &CreatorPrefs,
    ) -> Result<()> {
        let before = self.creator_prefs(site, service, creator_id)?;
        let conn = self.db.conn()?;
        conn.execute(
            "INSERT INTO creator_prefs (site, service, creator_id, skip_preview_gifs, skip_redgifs_copies)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(site, service, creator_id) DO UPDATE SET
               skip_preview_gifs = excluded.skip_preview_gifs, skip_redgifs_copies = excluded.skip_redgifs_copies",
            params![site.as_str(), service, creator_id, prefs.skip_preview_gifs, prefs.skip_redgifs_copies],
        )?;
        if before.skip_redgifs_copies != prefs.skip_redgifs_copies {
            drop(conn);
            self.recount_redgifs_posts(site, service, creator_id, prefs.skip_redgifs_copies)?;
            if before.skip_preview_gifs == prefs.skip_preview_gifs {
                return Ok(());
            }
            return self.set_creator_prefs(site, service, creator_id, prefs);
        }
        if before.skip_preview_gifs == prefs.skip_preview_gifs {
            return Ok(());
        }
        let ids: Vec<String> = conn
            .prepare("SELECT post_id FROM library_posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3")?
            .query_map(params![site.as_str(), service, creator_id], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        for id in ids {
            let Some(p) = Self::cached_post_on(&conn, site, service, creator_id, &id)? else {
                continue;
            };
            // The stored post may not list its MEGA/Drive files, so count
            // only the preview GIFs and adjust by them.
            let gifs = crate::variants::skipped(&p.files, false, true).len() as i64;
            let has_video = gifs > 0 || !crate::external::post_links(&p).is_empty();
            let n = if gifs > 0 {
                gifs
            } else if has_video {
                p.files
                    .iter()
                    .filter(|f| {
                        f.name.to_ascii_lowercase().ends_with(".gif")
                            && crate::external::detect(&f.url).is_none()
                    })
                    .count() as i64
            } else {
                0
            };
            if n == 0 {
                continue;
            }
            let delta = if prefs.skip_preview_gifs { -n } else { n };
            conn.execute(
                "UPDATE library_posts SET file_count = MAX(0, file_count + ?5)
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                params![site.as_str(), service, creator_id, id, delta],
            )?;
        }
        Ok(())
    }

    /// Is this file of the post already in the library and on disk?
    /// Matches by URL, or by content hash (URLs change when sites move).
    fn file_in_library(local: &[LocalFile], f: &crate::sites::MediaFile) -> bool {
        // Signed links change their query string on every fetch, so compare
        // without it (the path identifies the file).
        let key = |u: &str| u.split('?').next().unwrap_or(u).to_string();
        // Only original-quality files count; a lower-quality stand-in means
        // the original should still be tried.
        local.iter().filter(|l| l.quality.is_none()).any(|l| {
            if let (Some(expected), Some(saved)) = (f.sha256.as_deref(), l.sha256.as_deref()) {
                return expected.eq_ignore_ascii_case(saved);
            }
            l.url == f.url || key(&l.url) == key(&f.url)
        })
    }

    /// Cheap completeness check from the library alone (no post data needed).
    pub fn library_says_complete(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Result<bool> {
        let conn = self.db.conn()?;
        let count: Option<i64> = conn
            .query_row(
                "SELECT file_count FROM library_posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
                params![site.as_str(), service, creator_id, post_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(count) = count.filter(|c| *c > 0) else {
            return Ok(false);
        };
        let local = self.library_for_post(&conn, site, service, creator_id, post_id)?;
        let full = local.iter().filter(|l| l.quality.is_none()).count() as i64;
        if full < count {
            return Ok(false);
        }
        let Some(mut post) = Self::cached_post_on(&conn, site, service, creator_id, post_id)?
        else {
            return Ok(true);
        };
        let external = Self::external_attachments_on(&conn, &post, &self.settings())?;
        if external.missing > 0 {
            return Ok(false);
        }
        merge_external_files(&mut post, external.files);
        // The stored wanted count is only a hint: a refreshed post can gain
        // a new hosted attachment or a new hash with the same filename.
        let elsewhere = self.post_files_elsewhere(&conn, &post)?;
        let missing: Vec<_> = post.files.iter().filter(|f| {
            !Self::file_in_library(&local, f)
                && !f.sha256.as_ref().is_some_and(|h| elsewhere.contains(h))
                && !(crate::external::detect(&f.url).is_some() && elsewhere.contains(&f.url))
        }).collect();
        if missing.is_empty() {
            return Ok(true);
        }
        // A saved preview/GIF cannot stand in for its newly listed original.
        // Real skips still count as intentional, including manual blocks.
        let skip = self.skip_list(&post);
        Ok(missing.iter().all(|f| skip.iter().any(|x| x.url == f.url)))
    }

    /// True when every file of the post is downloaded and on disk.
    pub fn post_complete(&self, post: &Post) -> Result<bool> {
        let conn = self.db.conn()?;
        let external = Self::external_attachments_on(&conn, post, &self.settings())?;
        if external.missing > 0 {
            return Ok(false);
        }
        let local =
            self.library_for_post(&conn, post.site, &post.service, &post.creator_id, &post.id)?;
        if !post.files.iter().all(|f| Self::file_in_library(&local, f)) {
            return Ok(false);
        }
        if external.files.is_empty() {
            return Ok(true);
        }
        let mut post = post.clone();
        let before = post.files.len();
        merge_external_files(&mut post, external.files);
        Ok(post.files[before..]
            .iter()
            .all(|f| Self::file_in_library(&local, f)))
    }

    // ---- queueing downloads -----------------------------------------------------

    fn is_handled(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Result<bool> {
        Ok(self
            .db
            .conn()?
            .prepare_cached(
                "SELECT 1 FROM handled_posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4",
            )?
            .exists(params![site.as_str(), service, creator_id, post_id])?)
    }

    fn mark_handled(&self, posts: &[Post]) -> Result<()> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT OR IGNORE INTO handled_posts (site, service, creator_id, post_id, handled_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for p in posts {
                st.execute(params![
                    p.site.as_str(),
                    p.service,
                    p.creator_id,
                    p.id,
                    now()
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Queue every file of a post that isn't already downloaded. Files whose
    /// earlier download failed or was paused are queued again. Returns the
    /// number of files (re)queued.
    pub fn enqueue_post(&self, post: &Post, creator_name: &str, priority: i64) -> Result<usize> {
        self.enqueue_post_files(post, creator_name, priority, None)
    }

    /// A preview unlock adds originals, not retries of previously requested
    /// full-quality jobs. The existing queue handles library/other-site dedup,
    /// creator rules, skipped files, blocked hashes and external attachments.
    pub(crate) fn enqueue_preview_originals(&self, post: &Post, creator_name: &str) -> Result<usize> {
        let conn=self.db.conn()?;
        let mut p=post.clone();
        merge_external_files(&mut p, Self::external_attachments_on(&conn, post, &self.settings())?.files);
        let known: Vec<(String,Option<String>)> = conn.prepare("SELECT url,sha256 FROM downloads
            WHERE site=?1 AND service=?2 AND creator_id=?3 AND post_id=?4 AND quality IS NULL AND revision IS NULL")?
            .query_map(params![p.site.as_str(),p.service,p.creator_id,p.id], |r|Ok((r.get(0)?,r.get(1)?)))?
            .collect::<std::result::Result<_,_>>()?;
        let only:Vec<String>=p.files.iter().filter(|f| !p.is_preview_attachment(f) &&
            !known.iter().any(|(url,hash)| match (hash.as_deref(),f.sha256.as_deref()) {
                (Some(a),Some(b)) => a.eq_ignore_ascii_case(b),
                _ => url.split('?').next()==f.url.split('?').next(),
            })).map(|f|f.url.clone()).collect();
        drop(conn);
        self.enqueue_post_mode(&p,creator_name,0,Some(&only),true,false)
    }

    /// `enqueue_post`, limited to the files in `only` when given.
    /// Record the post's files that are already in the download folder but
    /// not in the library (from an earlier version, another folder or file
    /// name pattern, or another site's copy of the post), so they count as
    /// downloaded without being fetched again. With `only`, just those
    /// files. Returns how many were recorded.
    pub fn take_in_from_disk(
        &self,
        post: &Post,
        creator_name: &str,
        only: Option<&[String]>,
    ) -> Result<usize> {
        if post.files.is_empty() {
            return Ok(0);
        }
        let mut s = self.settings();
        s.download_root = storage::absolute_root(&self.dirs, &s.download_root)
            .to_string_lossy()
            .into_owned();
        let skip = self.skip_list(post);
        let mut conn = self.db.conn()?;
        let elsewhere = self.post_files_elsewhere(&conn, post)?;
        let local =
            self.library_for_post(&conn, post.site, &post.service, &post.creator_id, &post.id)?;
        let candidates: Vec<(usize, &MediaFile)> = post
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                only.is_none_or(|o| o.contains(&f.url))
                    && !post.is_preview_attachment(f)
                    && !skip.iter().any(|x| x.url == f.url)
                    && !f.sha256.as_ref().is_some_and(|h| elsewhere.contains(h))
                    && !Self::file_in_library(&local, f)
            })
            .collect();
        if candidates.is_empty() {
            return Ok(0);
        }
        let pp = paths::post_paths(&s, post, creator_name);
        let taken: HashSet<String> = local.iter().map(|l| l.dest.clone()).collect();
        let found = crate::ondisk::find(&conn, &s, post, &pp, &candidates, &taken);
        if found.is_empty() {
            return Ok(0);
        }
        let tx = conn.transaction()?;
        let mut verified = 0;
        for (_, f) in &candidates {
            let Some((path, len)) = found.get(&f.url) else {
                continue;
            };
            // ondisk::find checked the actual bytes if a checksum was provided.
            if f.sha256.is_some() || f.md5.is_some() {
                verified += 1;
            }
            tx.execute(
                "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, sha256, size, completed_at, md5, uploaded)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(site, service, creator_id, post_id, url) DO UPDATE SET
                   dest = excluded.dest, size = excluded.size, completed_at = excluded.completed_at,
                   sha256 = COALESCE(excluded.sha256, sha256), missing_at = NULL, checked_at = excluded.completed_at",
                params![
                    post.site.as_str(), post.service, post.creator_id, post.id, f.url,
                    path.to_string_lossy(), f.name, f.sha256, len, now(), f.md5, f.uploaded,
                ],
            )?;
            tx.execute(
                "UPDATE downloads SET status = 'done', error = NULL, done_bytes = ?6, total_bytes = ?6, updated_at = ?7
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4 AND url = ?5
                   AND status != 'active'",
                params![post.site.as_str(), post.service, post.creator_id, post.id, f.url, len, now()],
            )?;
        }
        tx.commit()?;
        log::info!(
            "post {}: reused {} existing file(s); {verified} verified against an expected checksum",
            post.id, found.len(),
        );
        self.hydrus.push_wake.notify_one();
        let _ = self.app.emit("downloads-changed", ());
        Ok(found.len())
    }

    pub(crate) fn enqueue_post_files(
        &self,
        post: &Post,
        creator_name: &str,
        priority: i64,
        only: Option<&[String]>,
    ) -> Result<usize> {
        self.enqueue_post_mode(post, creator_name, priority, only, false, false)
    }

    pub(crate) fn enqueue_post_mode(
        &self,
        post: &Post,
        creator_name: &str,
        priority: i64,
        only: Option<&[String]>,
        defer_previews: bool,
        extract_archives: bool,
    ) -> Result<usize> {
        let mut s = self.settings();
        s.download_root = storage::absolute_root(&self.dirs, &s.download_root)
            .to_string_lossy()
            .into_owned();
        let external = {
            let conn = self.db.conn()?;
            Self::external_attachments_on(&conn, post, &s)?
        };
        let mut listed;
        let post = if external.files.is_empty() {
            post
        } else {
            listed = post.clone();
            merge_external_files(&mut listed, external.files);
            &listed
        };
        let source_post = post;
        let mut classified = source_post.clone();
        let fresh_source = !self.classify_preview_copy(&mut classified)?;
        let post = &classified;
        let skip = self.skip_list(post);
        // Preview metadata already loaded for this source must override old
        // "full" bookkeeping, without deleting or inspecting the file.
        if post.files.iter().any(|f| post.is_preview_attachment(f)) {
            self.note_preview_downloads(post)?;
        }
        // Tagged now, from what's stored (a few ms), so the tags are there
        // when its files are.
        let _ = self.auto_tags(post);
        self.block_rule_skips(post, &skip);
        // A lower version of a post whose better version is downloaded:
        // nothing of it is wanted, not even its folder.
        if only.is_none()
            && !post.files.is_empty()
            && (self.post_blocked(&post.service, &post.id)
                || post.files.iter().all(|f| {
                    skip.iter()
                        .any(|x| x.url == f.url && x.reason.starts_with(crate::versions::LOWER_VERSION))
                }))
        {
            if fresh_source { self.store_posts(std::slice::from_ref(source_post))?; }
            self.mark_handled(std::slice::from_ref(post))?;
            return Ok(0);
        }
        let pp = paths::post_paths(&s, post, creator_name);
        if s.write_metadata {
            if let Err(e) = self.write_metadata(post, creator_name, &pp.metadata) {
                log::warn!("could not write {}: {e}", pp.metadata.display());
            }
        }
        if s.write_link_files {
            self.write_link_files(post, creator_name, &pp);
        }
        // Keep the post's data (title, files, dates) for the Library page,
        // independent of the download queue.
        if fresh_source { self.store_posts(std::slice::from_ref(source_post))?; }
        // Files in their place that are another site's copy, not this one.
        self.release_borrowed_files(post)?;
        // Files already in the folder go in the library, not the queue.
        self.take_in_from_disk(post, creator_name, only)?;
        let mut conn = self.db.conn()?;
        // Files of this post already downloaded or queued from another site
        // (same platform post ID): same SHA-256, or the same linked file.
        let elsewhere = self.post_files_elsewhere(&conn, post)?;
        let on_other_site = |f: &MediaFile| {
            f.sha256.as_ref().is_some_and(|h| elsewhere.contains(h))
                || (crate::external::detect(&f.url).is_some() && elsewhere.contains(&f.url))
        };
        let local =
            self.library_for_post(&conn, post.site, &post.service, &post.creator_id, &post.id)?;
        let has_external = post.files.iter().any(|f| crate::external::detect(&f.url).is_some());
        let wanted = post
            .files
            .iter()
            .filter(|f| !on_other_site(f) && (!skip.iter().any(|x| x.url == f.url)
                || (has_external && Self::file_in_library(&local, f))))
            .count() as i64 + external.missing as i64;
        let tx = conn.transaction()?;
        let mut added = 0;
        {
            tx.execute(
                "INSERT INTO library_posts (site, service, creator_id, post_id, file_count, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(site, service, creator_id, post_id)
                 DO UPDATE SET file_count = excluded.file_count, updated_at = excluded.updated_at",
                params![post.site.as_str(), post.service, post.creator_id, post.id, wanted, now()],
            )?;
            let mut insert = tx.prepare_cached(
                "INSERT OR IGNORE INTO downloads
                   (site, service, creator_id, creator_name, post_id, post_title, url, dest, name, sha256, total_bytes,
                     status, priority, created_at, updated_at, fallbacks, md5, uploaded, quality, preserve_existing)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14, ?15, ?16, ?17, ?18, ?19)",
            )?;
            // An existing entry for this file: retry it unless it's running
            // or waiting. A "done" one isn't in the library (else it was
            // skipped above): the download finds it if it's in the folder.
            let mut requeue = tx.prepare_cached(
                "UPDATE downloads SET status = 'queued', attempts = 0, next_attempt_at = 0, error = NULL,
                   priority = MAX(priority, ?2), updated_at = ?3,
                   sha256 = COALESCE(?4, sha256), md5 = CASE WHEN ?4 IS NOT NULL THEN ?5 ELSE COALESCE(?5, md5) END
                 WHERE dest = ?1 AND status IN ('failed', 'paused', 'done')",
            )?;
            let mut old_external = tx.prepare_cached(
                "SELECT url FROM downloads WHERE dest = ?1 AND site = ?2 AND service = ?3
                    AND creator_id = ?4 AND post_id = ?5 AND status = 'failed'
                    AND revision IS NULL AND quality IS NULL",
            )?;
            let mut refresh_external = tx.prepare_cached(
                "UPDATE downloads SET url = ?2, name = ?3, sha256 = ?4, total_bytes = ?5,
                    md5 = ?6, uploaded = ?7, fallbacks = ?8, done_bytes = 0
                 WHERE dest = ?1",
            )?;
            let mut exact = tx.prepare_cached(
                "SELECT dest FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3
                   AND post_id = ?4 AND url = ?5 AND quality IS ?6 AND revision IS NULL
                   AND (sha256 IS NULL OR ?7 IS NULL OR sha256 = ?7 COLLATE NOCASE)
                 ORDER BY id DESC LIMIT 1",
            )?;
            let mut conflicting = tx.prepare_cached(
                "SELECT 1 FROM downloads WHERE dest = ?1
                 AND (site != ?2 OR service != ?3 OR creator_id != ?4 OR post_id != ?5
                    OR (sha256 IS NOT NULL AND ?6 IS NOT NULL AND sha256 != ?6 COLLATE NOCASE))",
            )?;
            let mut full_twin = tx.prepare_cached(
                "SELECT 1 FROM library_files WHERE service = ?1 AND post_id = ?2 AND missing_at IS NULL
                   AND quality IS NULL AND revision IS NULL AND lower(trim(name)) = lower(trim(?3)) LIMIT 1",
            )?;
            let count = post.files.len();
            for (idx, f) in post.files.iter().enumerate() {
                let preview = post.is_preview_attachment(f);
                if (defer_previews && preview) || only.is_some_and(|o| !o.contains(&f.url)) {
                    continue;
                }
                // Only new standalone originals get an extraction request.
                let mut extract_after = extract_archives && !preview && crate::extract::automatic_archive(&f.name)
                    && !crate::extract::spanned_zip_stem(&f.name).is_some_and(|stem| post.files.iter().any(|other|
                        crate::extract::spanned_zip_part(&other.name).is_some_and(|(base,_)| base.eq_ignore_ascii_case(stem))));
                if skip.iter().any(|x| x.url == f.url) {
                    continue; // a lower resolution of another file, or a preview GIF
                }
                if on_other_site(f) {
                    continue; // the same post's file, from another site
                }
                if Self::file_in_library(&local, f)
                    || (preview && (full_twin.exists(params![post.service, post.id, f.name])?
                        || local.iter().any(|l| l.quality.as_deref() == Some("preview")
                            && (l.url == f.url || f.sha256.as_deref().zip(l.sha256.as_deref())
                                .is_some_and(|(a,b)| a.eq_ignore_ascii_case(b))))))
                {
                    continue;
                }
                let quality = preview.then_some("preview");
                let mut dest = pp.post_dir.join(paths::file_name(&s, post, f, idx, count));
                if preview {
                    dest = crate::download::lowq_path(&dest, "preview");
                }
                if extract_after && !crate::extract::automatic_archive(&dest.to_string_lossy()) {
                    let ext = std::path::Path::new(&f.name).extension()
                        .ok_or_else(|| crate::error::Error::other("Archive has no file extension"))?;
                    let mut name = dest.file_name().unwrap_or_default().to_os_string();
                    name.push(".");
                    name.push(ext);
                    dest.set_file_name(name);
                }
                let mut preserve = preview || extract_after;
                let exact_dest: Option<String> = exact.query_row(
                    params![post.site.as_str(), post.service, post.creator_id, post.id, f.url, quality, f.sha256],
                    |r| r.get(0),
                ).optional()?;
                if let Some(existing) = exact_dest {
                    // Never add extraction intent to an existing job. Bulk
                    // downloads can still use their normal retry behavior.
                    if extract_after && only.is_some() { continue; }
                    extract_after = false;
                    preserve = preview;
                    dest = std::path::PathBuf::from(existing);
                } else if extract_after || conflicting.exists(params![dest.to_string_lossy(), post.site.as_str(),
                    post.service, post.creator_id, post.id, f.sha256])?
                {
                    dest = crate::download::verified_sibling(&tx, &dest)?;
                    preserve = true;
                }
                let dest_s = dest.to_string_lossy().into_owned();
                // A file in the folder that `take_in_from_disk` didn't
                // recognise is still found by the download itself, which
                // records it without fetching it.
                let inserted = insert.execute(params![
                    post.site.as_str(),
                    post.service,
                    post.creator_id,
                    creator_name,
                    post.id,
                    paths::post_title(post),
                    f.url,
                    dest_s,
                    f.name,
                    f.sha256,
                    f.size,
                    "queued",
                    priority,
                    now(),
                    (!extract_after && !preview && !f.alternates.is_empty())
                        .then(|| serde_json::to_string(&f.alternates).unwrap_or_default()),
                    f.md5,
                    f.uploaded,
                    quality,
                    preserve,
                ])?;
                if inserted > 0 {
                    if extract_after {
                        tx.execute("INSERT INTO archive_download_requests (download_id) VALUES (?1)", [tx.last_insert_rowid()])?;
                    }
                    added += 1;
                } else if !extract_after {
                    if crate::external::detect(&f.url).is_some() {
                        let old: Option<String> = old_external.query_row(
                            params![dest_s, post.site.as_str(), post.service, post.creator_id, post.id],
                            |r| r.get(0),
                        ).optional()?;
                        if old.is_some_and(|url| url != f.url && crate::external::detect(&url).is_some()) {
                            // A new share may hold different bytes. Do not append
                            // them to a partial transfer from the old link.
                            match std::fs::remove_file(crate::download::part_path(&dest)) {
                                Ok(()) => {}
                                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                                Err(e) => return Err(e.into()),
                            }
                            refresh_external.execute(params![
                                dest_s, f.url, f.name, f.sha256, f.size, f.md5, f.uploaded,
                                (!f.alternates.is_empty()).then(|| serde_json::to_string(&f.alternates).unwrap_or_default()),
                            ])?;
                        }
                    }
                    added += requeue.execute(params![dest_s, priority, now(), f.sha256, f.md5])?;
                }
            }
        }
        tx.commit()?;
        drop(conn);
        // Downloading a selected file doesn't handle the rest of its post.
        if only.is_none() {
            self.mark_handled(std::slice::from_ref(post))?;
        }
        // Its files may be on the creator's other sites too: look there, so
        // the queue can spread them over the sites.
        if only.is_none() && s.share_download_load
            && post
                .files
                .iter()
                .any(|f| crate::external::detect(&f.url).is_none())
        {
            self.mirrors
                .want(post.site, &post.service, &post.creator_id, &post.id);
        }
        // The higher version may have a working thumbnail but a broken
        // full file link. Resolve a lower version without changing the
        // higher post's files, count or retry eligibility.
        if only.is_none() && (external.unavailable || (post.files.is_empty() && post.is_detail)) {
            added += self.queue_version_backup(
                post.site.as_str(),
                &post.service,
                &post.creator_id,
                &post.id,
            )?;
        }
        if s.download_earlier_versions && only.is_none() && !post.revisions.is_empty() {
            added += self.enqueue_revision_files(post, creator_name, priority, |_, _| true)?;
        }
        if added > 0 {
            self.dl_wake.notify_one();
            let _ = self.app.emit("downloads-changed", ());
        }
        Ok(added)
    }

    /// Queue files of the post's earlier versions that `want` picks, into
    /// `<post folder>/Earlier versions/<date> [<revision>]/` under their own
    /// names. Returns how many were queued.
    pub fn enqueue_revision_files(
        &self,
        post: &Post,
        creator_name: &str,
        priority: i64,
        want: impl Fn(&crate::revisions::Revision, &MediaFile) -> bool,
    ) -> Result<usize> {
        let mut s = self.settings();
        s.download_root = storage::absolute_root(&self.dirs, &s.download_root)
            .to_string_lossy()
            .into_owned();
        let pp = paths::post_paths(&s, post, creator_name);
        let conn = self.db.conn()?;
        let local =
            self.library_for_post(&conn, post.site, &post.service, &post.creator_id, &post.id)?;
        let mut insert = conn.prepare_cached(
            "INSERT OR IGNORE INTO downloads
               (site, service, creator_id, creator_name, post_id, post_title, url, dest, name, sha256, total_bytes,
                status, priority, created_at, updated_at, revision, md5, uploaded)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'queued', ?12, ?13, ?13, ?14, ?15, ?16)",
        )?;
        let mut requeue = conn.prepare_cached(
            "UPDATE downloads SET status = 'queued', attempts = 0, next_attempt_at = 0, error = NULL,
               priority = MAX(priority, ?2), updated_at = ?3
             WHERE dest = ?1 AND status IN ('failed', 'paused')",
        )?;
        let off = &s.disabled_sources;
        let mut added = 0;
        for r in &post.revisions {
            let dir = pp
                .post_dir
                .join(crate::revisions::FOLDER)
                .join(paths::sanitize(&r.folder()));
            for f in &r.files {
                if !want(r, f)
                    || Self::file_in_library(&local, f)
                    || off.contains(&crate::sources::source_of(&f.url, post.site.as_str()))
                {
                    continue;
                }
                let dest = dir.join(paths::sanitize(&f.name));
                let dest_s = dest.to_string_lossy().into_owned();
                let n = insert.execute(params![
                    post.site.as_str(),
                    post.service,
                    post.creator_id,
                    creator_name,
                    post.id,
                    paths::post_title(post),
                    f.url,
                    dest_s,
                    f.name,
                    f.sha256,
                    f.size,
                    priority,
                    now(),
                    r.id,
                    f.md5,
                    f.uploaded,
                ])?;
                added += if n > 0 {
                    n
                } else {
                    requeue.execute(params![dest_s, priority, now()])?
                };
            }
        }
        if added > 0 {
            log::info!(
                "post {}: queued {added} file(s) of earlier versions",
                post.id
            );
            self.dl_wake.notify_one();
            let _ = self.app.emit("downloads-changed", ());
        }
        Ok(added)
    }

    /// A file of the post failed for good: queue what earlier versions have
    /// in its place, if anything (the old link of a dead external link; a
    /// file of the same name). Returns how many were queued.
    pub fn queue_revision_backup(
        &self,
        site: &str,
        service: &str,
        creator_id: &str,
        post_id: &str,
        failed_url: &str,
        failed_name: &str,
    ) -> Result<usize> {
        let Ok(site) = SiteId::parse(site) else {
            return Ok(0);
        };
        let Some(post) = self.cached_post(site, service, creator_id, post_id)? else {
            return Ok(0);
        };
        if post.revisions.is_empty() {
            return Ok(0);
        }
        let creator_name: String = self
            .db
            .conn()?
            .query_row(
                "SELECT creator_name FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4 LIMIT 1",
                params![site.as_str(), service, creator_id, post_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_else(|| creator_id.to_string());
        let external = crate::external::detect(failed_url).is_some();
        let n = self.enqueue_revision_files(&post, &creator_name, 0, |_, f| {
            if external {
                crate::external::detect(&f.url).is_some()
            } else {
                f.name.eq_ignore_ascii_case(failed_name)
            }
        })?;
        if n > 0 {
            log::info!("post {post_id}: {failed_name} can't be had; queued {n} file(s) from earlier versions instead");
        }
        Ok(n)
    }

    /// SHA-256s (and linked file URLs) of the files of this post that are
    /// on disk or in the queue from another site.
    fn post_files_elsewhere(&self, conn: &crate::db::Conn, post: &Post) -> Result<HashSet<String>> {
        let mut out = HashSet::new();
        let key = params![post.id, post.service, post.site.as_str()];
        let mut st = conn.prepare_cached(
            "SELECT sha256, url FROM library_files
             WHERE post_id = ?1 AND service = ?2 AND site != ?3 AND missing_at IS NULL AND quality IS NOT 'preview'",
        )?;
        let rows = st.query_map(key, |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (sha, url) = row?;
            out.extend(sha);
            out.insert(url);
        }
        let mut st = conn.prepare_cached(
            "SELECT sha256, url FROM downloads
             WHERE post_id = ?1 AND service = ?2 AND site != ?3 AND quality IS NOT 'preview' AND status IN ('queued', 'active', 'paused')",
        )?;
        let rows = st.query_map(key, |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (sha, url) = row?;
            out.extend(sha);
            out.insert(url);
        }
        Ok(out)
    }

    /// `stashddl://` link files: `<post id>` in the post folder and
    /// `<creator name>` in the creator folder, opening them in the app.
    fn write_link_files(&self, post: &Post, creator_name: &str, pp: &paths::PostPaths) {
        use crate::deeplink::{creator_link, post_link, write_link_file, write_link_file_renamed};
        let title = if post.title.trim().is_empty() {
            post.id.clone()
        } else {
            post.title.clone()
        };
        let p = post_link(post.site, &post.service, &post.creator_id, &post.id);
        let c = creator_link(post.site, &post.service, &post.creator_id);
        let name = if creator_name.is_empty() {
            post.creator_id.as_str()
        } else {
            creator_name
        };
        if let Err(e) = write_link_file(&pp.post_dir, &post.id, &p, &title) {
            log::warn!(
                "could not write link file in {}: {e}",
                pp.post_dir.display()
            );
        }
        // The creator's link is named after them (it used to be the id).
        if let Err(e) = write_link_file_renamed(&pp.creator_dir, &post.creator_id, name, &c, name) {
            log::warn!(
                "could not write link file in {}: {e}",
                pp.creator_dir.display()
            );
        }
    }

    /// One-time pass: link files for posts downloaded before link files
    /// existed, next to the files already on disk. Returns posts handled.
    pub fn backfill_link_files(&self) -> Result<usize> {
        // v2: creator links named after the creator instead of their id.
        const KEY: &str = "linkfiles.backfilled.v2";
        let s = self.settings();
        if !s.write_link_files || self.db.get_setting(KEY)?.is_some() {
            return Ok(0);
        }
        let flat = s.post_template.trim().is_empty();
        let rows: Vec<(String, String, String, String, String)> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT site, service, creator_id, post_id, MIN(dest) FROM library_files
                 GROUP BY site, service, creator_id, post_id",
            )?;
            let rows = st
                .query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<std::result::Result<_, _>>()?;
            rows
        };
        let mut n = 0;
        for (site, service, creator_id, post_id, dest) in rows {
            let Ok(site) = SiteId::parse(&site) else {
                continue;
            };
            let Some(post_dir) = std::path::Path::new(&dest).parent().filter(|d| d.is_dir()) else {
                continue;
            };
            let creator_dir = if flat {
                Some(post_dir)
            } else {
                post_dir.parent()
            };
            let title = self
                .cached_post(site, &service, &creator_id, &post_id)
                .ok()
                .flatten()
                .map(|p| p.title)
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| post_id.clone());
            let link = crate::deeplink::post_link(site, &service, &creator_id, &post_id);
            let _ = crate::deeplink::write_link_file(post_dir, &post_id, &link, &title);
            if let Some(cd) = creator_dir {
                let link = crate::deeplink::creator_link(site, &service, &creator_id);
                let name = self
                    .local_creator(site, &service, &creator_id)
                    .ok()
                    .flatten()
                    .map(|c| c.name)
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| creator_id.clone());
                let _ =
                    crate::deeplink::write_link_file_renamed(cd, &creator_id, &name, &link, &name);
            }
            n += 1;
        }
        self.db.set_setting(KEY, &now().to_string())?;
        Ok(n)
    }

    /// Where a stored post's folder, post.json and link files are, by the
    /// current folder pattern and the creator name its files were saved under.
    pub(crate) fn post_paths_of(
        &self,
        site: &str,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Result<Option<paths::PostPaths>> {
        let Ok(site_id) = SiteId::parse(site) else {
            return Ok(None);
        };
        let Some(post) = self.cached_post(site_id, service, creator_id, post_id)? else {
            return Ok(None);
        };
        let name = crate::fileinfo::saved_creator_name(self, site, service, creator_id, post_id)?
            .or(post.creator_name.clone())
            .unwrap_or_else(|| creator_id.to_string());
        let mut s = self.settings();
        s.download_root = storage::absolute_root(&self.dirs, &s.download_root)
            .to_string_lossy()
            .into_owned();
        Ok(Some(paths::post_paths(&s, &post, &name)))
    }

    /// Update a post's post.json with what of it is saved (after its files
    /// were downloaded, or found gone): each file's `saved`, `savedAt` and,
    /// where the site gave none, the downloaded file's hashes, size,
    /// dimensions and duration. The rest of the file is kept as written.
    pub(crate) fn rewrite_post_json(&self, site: &str, service: &str, creator_id: &str, post_id: &str) -> Result<()> {
        if !self.settings().write_metadata {
            return Ok(());
        }
        let Ok(site_id) = SiteId::parse(site) else {
            return Ok(());
        };
        let Some(path) = self.post_paths_of(site, service, creator_id, post_id)?.map(|p| p.metadata) else {
            return Ok(());
        };
        // Only a post.json that's there (the post may have been moved, or
        // written without one).
        let Ok(bytes) = std::fs::read(&path) else {
            log::debug!("post {post_id}: no {} to update", path.display());
            return Ok(());
        };
        let Ok(mut meta) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return Ok(());
        };
        if meta.get("id").and_then(|v| v.as_str()) != Some(post_id) {
            return Ok(());
        }
        let saved = crate::fileinfo::saved_files(self, site_id, service, creator_id, post_id)?;
        let iso = |t: i64| chrono::DateTime::from_timestamp(t, 0).map(|d| d.to_rfc3339());
        let mut changed = false;
        for f in meta
            .get_mut("files")
            .and_then(|f| f.as_array_mut())
            .into_iter()
            .flatten()
        {
            let Some(obj) = f.as_object_mut() else { continue };
            let l = obj.get("url").and_then(|u| u.as_str()).and_then(|u| saved.get(u));
            let mut set = |k: &str, v: serde_json::Value, only_if_empty: bool| {
                let cur = obj.get(k);
                if (only_if_empty && cur.is_some_and(|c| !c.is_null())) || cur == Some(&v) {
                    return;
                }
                obj.insert(k.to_string(), v);
                changed = true;
            };
            set("saved", l.is_some().into(), false);
            set("savedAt", l.and_then(|l| iso(l.completed_at)).into(), false);
            if let Some(l) = l {
                set("sha256", l.sha256.clone().into(), true);
                set("md5", l.md5.clone().into(), true);
                set("size", l.size.into(), true);
                set("width", l.width.into(), true);
                set("height", l.height.into(), true);
                set("durationMs", l.duration_ms.into(), true);
            }
        }
        if changed {
            write_post_metadata(&path, &meta)?;
        }
        Ok(())
    }

    fn write_metadata(
        &self,
        post: &Post,
        creator_name: &str,
        path: &std::path::Path,
    ) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let s = self.settings();
        let iso = |t: i64| chrono::DateTime::from_timestamp(t, 0).map(|d| d.to_rfc3339());
        // Archive passwords, kept here too so they survive without the app's database.
        let names: Vec<String> = post.files.iter().map(|f| f.name.clone()).collect();
        let mut passwords = crate::passwords::find(post.html.as_deref(), &post.text, &names);
        // Passwords that opened this post's archives, and those an earlier
        // post.json had (the post's text may have changed since).
        let archive_pws =
            self.archive_passwords_of_post(post.site, &post.service, &post.creator_id, &post.id);
        let earlier = passwords_in_file(path, &post.id);
        for pw in post
            .passwords
            .iter()
            .chain(archive_pws.values())
            .chain(earlier.iter())
        {
            if !passwords.contains(pw) {
                passwords.push(pw.clone());
            }
        }
        // What of it is saved, by the library (the folder isn't read).
        let saved = crate::fileinfo::saved_files(self, post.site, &post.service, &post.creator_id, &post.id)
            .unwrap_or_default();
        let meta = serde_json::json!({
            "site": post.site.as_str(),
            "service": post.service,
            "creator": { "id": post.creator_id, "name": creator_name },
            "id": post.id,
            "url": self.post_url(post.site, &post.service, &post.creator_id, &post.id),
            "title": post.title,
            "text": post.text,
            "html": post.html,
            "published": iso(post.published),
            "added": iso(post.added),
            "tags": post.tags,
            "passwords": passwords,
            "archivePasswords": archive_pws,
            "link": post.embed,
            "files": post.files.iter().enumerate().map(|(i, f)| {
                let l = saved.get(&f.url);
                serde_json::json!({
                    // `name` is the file's own name (on external hosts, the
                    // host's name for it); `savedAs` is the name on disk.
                    "name": f.name, "savedAs": paths::file_name(&s, post, f, i, post.files.len()),
                    "url": f.url, "host": crate::external::detect(&f.url).map(|h| h.label()),
                    // Whether it's downloaded, and when.
                    "saved": l.is_some(),
                    "savedAt": l.and_then(|l| iso(l.completed_at)),
                    // The site's values, else those of the downloaded file.
                    "sha256": f.sha256.clone().or_else(|| l.and_then(|l| l.sha256.clone())),
                    "md5": f.md5.clone().or_else(|| l.and_then(|l| l.md5.clone())),
                    "size": f.size.or_else(|| l.and_then(|l| l.size)),
                    "width": f.width.or_else(|| l.and_then(|l| l.width)),
                    "height": f.height.or_else(|| l.and_then(|l| l.height)),
                    "durationMs": f.duration_ms.or_else(|| l.and_then(|l| l.duration_ms)),
                })
            }).collect::<Vec<_>>(),
            "savedBy": concat!("StashDDL ", env!("CARGO_PKG_VERSION")),
        });
        write_post_metadata(path, &meta)?;
        Ok(())
    }

    pub async fn download_post(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
    ) -> Result<usize> {
        self.download_post_mode(site, service, creator_id, post_id, false).await
    }

    pub(crate) async fn download_post_mode(
        &self, site: SiteId, service: &str, creator_id: &str, post_id: &str, extract_archives: bool,
    ) -> Result<usize> {
        let post = self.post(site, service, creator_id, post_id).await?;
        let name = match &post.creator_name {
            Some(n) => n.clone(),
            None => self.creator_name(site, service, creator_id).await,
        };
        // Manual single-post downloads jump the queue.
        self.enqueue_post_mode(&post, &name, 10, None, false, extract_archives)
    }

    /// Queue only exact file URLs from the cached copies this post can show.
    pub fn download_post_selection(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
        all_mirrors: bool,
        urls: Vec<String>,
    ) -> Result<usize> {
        self.download_post_selection_mode(site, service, creator_id, post_id, all_mirrors, urls, false)
    }

    pub(crate) fn download_post_selection_mode(
        &self, site: SiteId, service: &str, creator_id: &str, post_id: &str, all_mirrors: bool,
        urls: Vec<String>, extract_after: bool,
    ) -> Result<usize> {
        if extract_after && urls.len() != 1 {
            return Err(crate::error::Error::other("Select one standalone archive to download and extract"));
        }
        let mut pending: HashSet<String> = urls.into_iter().collect();
        if pending.is_empty() {
            return Ok(0);
        }
        let copies = if all_mirrors {
            self.creator_copies(site, service, creator_id)
        } else {
            vec![(site, creator_id.to_owned())]
        };
        let mut total = 0;
        for (source, cid) in copies {
            let post = {
                let conn = self.db.conn()?;
                let Some(post) = Self::cached_post_on(&conn, source, service, &cid, post_id)? else {
                    continue;
                };
                self.with_cached_extras(&conn, post)
            };
            let selected: Vec<String> = post
                .files
                .iter()
                .filter(|f| pending.contains(&f.url) && (!extract_after || (!post.is_preview_attachment(f) && crate::extract::automatic_archive(&f.name))))
                .map(|f| f.url.clone())
                .collect();
            if selected.is_empty() {
                continue;
            }
            let creator = match &post.creator_name {
                Some(name) => name.clone(),
                None => self.local_creator(source, service, &cid)?
                    .map_or(cid, |creator| creator.name),
            };
            total += self.enqueue_post_mode(&post, &creator, 10, Some(&selected), false, extract_after)?;
            for url in selected {
                pending.remove(&url);
            }
            if pending.is_empty() {
                break;
            }
        }
        Ok(total)
    }

    /// Page through a creator's posts newest-first. With `stop_at_handled`,
    /// paging stops at the first page made up entirely of handled posts and
    /// only unhandled posts are returned.
    /// A creator's whole post list (posts and DMs). After one full read,
    /// the stored list is kept up to date from the creator's "updated" time:
    /// unchanged, the stored list is used as it is; changed, only the newest
    /// pages are read (until one holds nothing new). The site is read in full
    /// again when the last full read is older than `full_every` seconds
    /// (0: always), to catch edits to older posts that "updated" may not show.
    pub async fn all_creator_posts(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        full_every: Option<i64>,
        progress: impl Fn(usize),
    ) -> Result<Vec<Post>> {
        if !trusts_updated(site) {
            return self
                .collect_posts(site, service, creator_id, false, progress)
                .await;
        }
        let updated = self
            .creator(site, service, creator_id)
            .await
            .map(|c| c.updated)
            .unwrap_or(0);
        let sync = self
            .creator_sync(site, service, creator_id)?
            .filter(|s| full_every.is_none_or(|every| now() - s.1 < every));
        if let Some((synced, _)) = sync {
            if !(updated > 0 && updated <= synced) {
                self.collect_new_posts(site, service, creator_id, &progress)
                    .await?;
                self.mark_synced(site, service, creator_id, updated, false)?;
            }
            let posts = self.stored_creator_posts(site, service, creator_id)?;
            progress(posts.len());
            return Ok(posts);
        }
        let posts = self
            .collect_posts(site, service, creator_id, false, progress)
            .await?;
        self.mark_synced(site, service, creator_id, updated, true)?;
        Ok(posts)
    }

    /// Read a creator's newest pages (posts, then DMs) into the stored list,
    /// stopping at the first page that holds only posts already stored.
    async fn collect_new_posts(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        progress: &impl Fn(usize),
    ) -> Result<()> {
        let known: HashSet<String> = self
            .stored_creator_posts(site, service, creator_id)?
            .into_iter()
            .map(|p| p.id)
            .collect();
        let kinds: &[bool] = if site.has_dms() {
            &[false, true]
        } else {
            &[false]
        };
        let mut found = 0;
        for &dms in kinds {
            let mut q = PostQuery {
                dms,
                ..Default::default()
            };
            loop {
                let page = self
                    .fetch_creator_posts(site, service, creator_id, &q, None)
                    .await?;
                let n = page.items.len();
                let new = page.items.iter().filter(|p| !known.contains(&p.id)).count();
                found += new;
                progress(found);
                if new == 0 || !page.has_more || n == 0 {
                    break;
                }
                q.offset = page.next_offset;
            }
        }
        Ok(())
    }

    /// A creator's stored posts, newest first.
    fn stored_creator_posts(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<Vec<Post>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT data FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3 ORDER BY published DESC",
        )?;
        let rows = st
            .query_map(params![site.as_str(), service, creator_id], |r| {
                json_col::<Post>(r.get(0)?)
            })?
            .filter_map(|r| r.ok())
            .collect();
        Ok(rows)
    }

    /// (the creator's "updated" time at the last read, when the list was
    /// last read in full).
    fn creator_sync(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<Option<(i64, i64)>> {
        Ok(self
            .db
            .conn()?
            .query_row(
                "SELECT updated, full_at FROM creator_sync WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                params![site.as_str(), service, creator_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    fn mark_synced(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        updated: i64,
        full: bool,
    ) -> Result<()> {
        self.db.conn()?.execute(
            "INSERT INTO creator_sync (site, service, creator_id, updated, full_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(site, service, creator_id) DO UPDATE SET
               updated = excluded.updated,
               full_at = CASE WHEN ?6 THEN excluded.full_at ELSE full_at END",
            params![site.as_str(), service, creator_id, updated, now(), full],
        )?;
        Ok(())
    }

    /// A page of a creator's posts from the stored list, when it is complete
    /// and up to date (see `all_creator_posts`): no request to the site, and
    /// pages as long as the stored list allows.
    fn stored_posts_page(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        q: &PostQuery,
        updated: i64,
    ) -> Result<Option<Page<Post>>> {
        let plain = |o: &Option<String>| o.as_deref().is_none_or(|s| s.trim().is_empty());
        if q.dms || !plain(&q.q) || !plain(&q.tag) || !plain(&q.media_type) || !plain(&q.sort) {
            return Ok(None);
        }
        let Some((synced, _)) = self.creator_sync(site, service, creator_id)? else {
            return Ok(None);
        };
        if updated <= 0 || updated > synced {
            return Ok(None);
        }
        const PAGE: i64 = 100;
        let conn = self.db.conn()?;
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND id NOT LIKE 'dm-%'",
            params![site.as_str(), service, creator_id],
            |r| r.get(0),
        )?;
        let mut st = conn.prepare_cached(
            "SELECT data FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND id NOT LIKE 'dm-%'
             ORDER BY published DESC, id DESC LIMIT ?4 OFFSET ?5",
        )?;
        let items: Vec<Post> = st
            .query_map(
                params![site.as_str(), service, creator_id, PAGE, q.offset.max(0)],
                |r| json_col::<Post>(r.get(0)?),
            )?
            .filter_map(|r| r.ok())
            .collect();
        let next_offset = q.offset.max(0) + items.len() as i64;
        Ok(Some(Page {
            has_more: next_offset < total,
            offset: q.offset,
            next_offset,
            total: Some(total),
            items,
        }))
    }

    pub async fn collect_posts(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        stop_at_handled: bool,
        progress: impl Fn(usize),
    ) -> Result<Vec<Post>> {
        let mut out = Vec::new();
        // Posts, then DMs on sites that publish them (cum.st).
        let kinds: &[bool] = if site.has_dms() {
            &[false, true]
        } else {
            &[false]
        };
        for &dms in kinds {
            let mut q = PostQuery {
                dms,
                ..Default::default()
            };
            loop {
                let page = self
                    .fetch_creator_posts(site, service, creator_id, &q, None)
                    .await?;
                let n = page.items.len() as i64;
                let mut all_known = n > 0;
                for p in page.items {
                    if stop_at_handled && self.is_handled(site, service, creator_id, &p.id)? {
                        continue;
                    }
                    all_known = false;
                    out.push(p);
                }
                progress(out.len());
                if (stop_at_handled && all_known) || !page.has_more || n == 0 {
                    break;
                }
                q.offset = page.next_offset;
            }
        }
        Ok(out)
    }

    /// Queue every post of a creator (runs in the background).
    pub fn download_creator(
        self: &Arc<Self>,
        site: SiteId,
        service: String,
        creator_id: String,
    ) -> Result<()> {
        let key = format!("{}:{}:{}", site.as_str(), service, creator_id);
        if !self.creator_jobs.lock().insert(key.clone()) {
            return Err(Error::other("this creator is already being queued"));
        }
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            let name = me.creator_name(site, &service, &creator_id).await;
            let result = me.queue_creator_backfill(site, &service, &creator_id, &name, |message| {
                me.emit_job("creator", key.clone(), message, false);
            }).await;
            me.creator_jobs.lock().remove(&key);
            match result {
                Ok((p, f, c)) => me.emit_job(
                    "creator",
                    key,
                    format!(
                        "{name}: queued {f} files from {p} posts ({c} already fully downloaded)"
                    ),
                    true,
                ),
                Err(e) => me.emit_job("creator", key, format!("{name}: {e}"), true),
            }
        });
        Ok(())
    }

    /// Explicit backfills consider all posts, not only those that have never
    /// been handled by the incremental follow checker.
    async fn queue_creator_backfill(
        &self, site: SiteId, service: &str, creator_id: &str, name: &str,
        progress: impl Fn(String),
    ) -> Result<(usize, usize, usize)> {
        let posts = self
            .all_creator_posts(site, service, creator_id, Some(FULL_RESYNC_SECS), |n| {
                progress(format!("{name}: found {n} posts…"))
            })
            .await?;
        // Complete posts are skipped; partial ones get their missing
        // or failed files queued again.
        let (mut files, mut complete) = (0, 0);
        for (i, p) in posts.iter().enumerate() {
            if self.library_says_complete(site, service, creator_id, &p.id)? {
                complete += 1;
                continue;
            }
            // Some sites only give real file links in the post detail.
            let detail;
            // DM lists have no dates, so DMs get their detail too.
            let has_external = !Self::required_external_links(p, &self.settings()).is_empty();
            let p = if (site.downloads_need_detail() || is_dm_id(&p.id)) && !p.is_detail {
                if i % 10 == 0 {
                    progress(format!("{name}: reading posts {}/{}…", i + 1, posts.len()));
                }
                detail = self
                    .post(site, service, creator_id, &p.id)
                    .await
                    .unwrap_or_else(|_| p.clone());
                &detail
            } else if has_external {
                detail = self.finish_post(p.clone()).await?;
                &detail
            } else {
                p
            };
            if self.post_complete(p)? {
                complete += 1;
                continue;
            }
            files += self.enqueue_post(p, name, 0)?;
        }
        Ok((posts.len(), files, complete))
    }

    /// Record a finished download in the library. When an original-quality
    /// file completes, any lower-quality stand-in for it is deleted.
    pub fn record_in_library(&self, download_id: i64) -> Result<()> {
        // A new file for Hydrus.
        self.hydrus.push_wake.notify_one();
        let conn = self.db.conn()?;
        conn.execute(
            "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, sha256, size, completed_at, quality, original_url, revision, md5, uploaded)
             SELECT site, service, creator_id, post_id, url, dest, name, sha256, total_bytes, ?2, quality, original_url, revision, md5, uploaded
             FROM downloads WHERE id = ?1
             ON CONFLICT(site, service, creator_id, post_id, url) DO UPDATE SET
               dest = excluded.dest, name = excluded.name, sha256 = excluded.sha256, size = excluded.size,
               completed_at = excluded.completed_at, quality = excluded.quality, original_url = excluded.original_url,
               revision = excluded.revision, md5 = excluded.md5, uploaded = excluded.uploaded,
               width = CASE WHEN library_files.dest != excluded.dest THEN NULL ELSE width END,
               height = CASE WHEN library_files.dest != excluded.dest THEN NULL ELSE height END,
               duration_ms = CASE WHEN library_files.dest != excluded.dest THEN NULL ELSE duration_ms END,
               missing_at = NULL, checked_at = excluded.completed_at",
            params![download_id, now()],
        )?;
        if conn.query_row("SELECT preserve_existing FROM downloads WHERE id = ?1", [download_id], |r| r.get::<_, bool>(0))? {
            // A verified sibling must not trigger automatic cleanup of the
            // mismatched copy or other potentially related files.
            return Ok(());
        }
        Self::retire_lower_quality(&conn, download_id)?;
        drop(conn);
        self.keep_larger_copy(download_id)?;
        Ok(())
    }

    /// A deduplicated original completes the same quality upgrade as a
    /// newly stored original. Retain any lower-quality bytes still referenced.
    fn retire_lower_quality(conn: &rusqlite::Connection, download_id: i64) -> Result<()> {
        let row: Option<(String, String, String, String, String, Option<String>)> = conn
            .query_row(
                "SELECT site, service, creator_id, post_id, url, quality FROM downloads WHERE id = ?1",
                [download_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        if let Some((site, service, creator_id, post_id, url, None)) = row {
            // The original is complete: retire lower-quality stand-ins.
            let mut st = conn.prepare(
                "SELECT id, dest FROM library_files
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4
                   AND quality IS NOT NULL AND original_url = ?5",
            )?;
            let old: Vec<(i64, String)> = st
                .query_map(params![site, service, creator_id, post_id, url], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<std::result::Result<_, _>>()?;
            for (id, dest) in old {
                let shared: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM library_files WHERE dest=?1 AND id<>?2)",
                    params![dest,id], |r| r.get(0),
                )?;
                if !shared { let _ = std::fs::remove_file(&dest); }
                conn.execute(
                    "DELETE FROM downloads WHERE status='done' AND EXISTS (SELECT 1 FROM library_files l
                        WHERE l.id=?1 AND l.site=downloads.site AND l.service=downloads.service
                          AND l.creator_id=downloads.creator_id AND l.post_id=downloads.post_id AND l.url=downloads.url)",
                    [id],
                )?;
                conn.execute("DELETE FROM library_files WHERE id = ?1", [id])?;
                log::info!("replaced lower-quality {dest} with the original");
            }
        }
        Ok(())
    }

    /// The same post's file of the same name downloaded through two sites
    /// as different files (one site keeps a smaller, recompressed copy):
    /// the larger stays and the smaller is deleted (and not fetched again).
    fn keep_larger_copy(&self, download_id: i64) -> Result<()> {
        let conn = self.db.conn()?;
        let row: Option<(i64, String, String, String, String, String, Option<String>)> = conn
            .query_row(
                "SELECT l.id, l.site, l.service, l.post_id, l.name, l.dest, l.sha256 FROM downloads d
                 JOIN library_files l ON l.site = d.site AND l.service = d.service AND l.creator_id = d.creator_id
                   AND l.post_id = d.post_id AND l.url = d.url
                 WHERE d.id = ?1",
                [download_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .optional()?;
        let Some((id, site, service, post_id, name, dest, sha)) = row else { return Ok(()) };
        // Per site, the files of the post with this name: one each, or the
        // name can't tell them apart.
        let mut st = conn.prepare(
            "SELECT id, site, dest, sha256 FROM library_files
             WHERE service = ?1 AND post_id = ?2 AND lower(trim(name)) = lower(trim(?3))
               AND missing_at IS NULL AND quality IS NULL",
        )?;
        let same: Vec<(i64, String, String, Option<String>)> = st
            .query_map(params![service, post_id, name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<_, _>>()?;
        drop(st);
        drop(conn);
        if same.iter().filter(|x| x.1 == site).count() != 1 {
            return Ok(());
        }
        let size = |d: &str| std::fs::metadata(d).map(|m| m.len()).unwrap_or(0);
        let mine = size(&dest);
        for (oid, osite, odest, osha) in same {
            if osite == site || odest == dest || mine == 0 {
                continue;
            }
            if sha.is_some() && osha.as_ref().zip(sha.as_ref()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b)) {
                continue;
            }
            let theirs = size(&odest);
            if theirs == 0 || theirs == mine {
                continue;
            }
            let smaller = if theirs < mine { oid } else { id };
            log::info!(
                "{name}: {} copy is larger ({mine} vs {theirs} bytes); deleting the smaller one",
                if theirs < mine { &site } else { &osite }
            );
            self.delete_library_file_as(smaller, false, true, false)?;
            if smaller == id {
                break;
            }
        }
        Ok(())
    }

    /// A download whose place holds another site's larger copy of the file:
    /// it counts as that file (its own hash not known to be the file's).
    pub fn record_kept_larger(&self, download_id: i64, existing: &str) -> Result<()> {
        let conn = self.db.conn()?;
        let size = std::fs::metadata(existing).map(|m| m.len() as i64).ok();
        conn.execute(
            "UPDATE downloads SET status = 'done', error = ?2, sha256=NULL, md5=NULL, total_bytes = COALESCE(?3, total_bytes),
               done_bytes = COALESCE(?3, total_bytes, done_bytes), updated_at = ?4 WHERE id = ?1",
            params![download_id, "Another site's copy of this file is larger; kept that one.", size, now()],
        )?;
        conn.execute(
            "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, sha256, size, completed_at, uploaded)
             SELECT site, service, creator_id, post_id, url, ?2, name, NULL, ?3, ?4, uploaded FROM downloads WHERE id = ?1
             ON CONFLICT(site, service, creator_id, post_id, url) DO UPDATE SET
               dest = excluded.dest, sha256 = NULL, md5 = NULL, size = excluded.size, completed_at = excluded.completed_at,
               missing_at = NULL, checked_at = excluded.completed_at",
            params![download_id, existing, size, now()],
        )?;
        Ok(())
    }

    /// Library rows of this post's site that share their file with another
    /// site's row: when the file there isn't this site's file (its hash
    /// differs), the row is dropped so the file is downloaded again and the
    /// larger copy kept. (Before, a file in its place counted as downloaded
    /// whatever it was.)
    fn release_borrowed_files(&self, post: &Post) -> Result<()> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT l.id, l.dest, l.sha256,
                    (SELECT COUNT(*) FROM library_files o WHERE o.dest = l.dest AND o.site != l.site AND
                       (o.sha256 IS NULL OR lower(o.sha256) != lower(l.sha256)))
             FROM library_files l
             WHERE l.site = ?1 AND l.service = ?2 AND l.creator_id = ?3 AND l.post_id = ?4
               AND l.sha256 IS NOT NULL AND l.missing_at IS NULL AND l.quality IS NULL",
        )?;
        let rows: Vec<(i64, String, String, i64)> = st
            .query_map(params![post.site.as_str(), post.service, post.creator_id, post.id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        drop(st);
        for (id, dest, sha, unsure) in rows {
            if unsure == 0 {
                continue;
            }
            let Ok(actual) = crate::download::sha256_of(std::path::Path::new(&dest)) else { continue };
            // What's there is known now: the other sites' unknown hashes too.
            conn.execute(
                "UPDATE library_files SET sha256 = ?2 WHERE dest = ?1 AND sha256 IS NULL",
                params![dest, actual],
            )?;
            if !actual.eq_ignore_ascii_case(&sha) {
                log::info!("{dest} is another site's copy, not {}'s: downloading that one to compare", post.site.as_str());
                conn.execute("DELETE FROM library_files WHERE id = ?1", [id])?;
            }
        }
        Ok(())
    }

    /// The download folder can be read (the NAS is up): only then does a
    /// missing file count as gone.
    pub fn download_root_reachable(&self) -> bool {
        let root = storage::absolute_root(&self.dirs, &self.settings().download_root);
        std::fs::metadata(root).is_ok_and(|m| m.is_dir())
    }

    /// A library file was looked for and isn't there (or is another size):
    /// the post no longer counts it as downloaded. Not while the download
    /// folder itself can't be reached.
    pub fn mark_missing(&self, dest: &str) -> Result<bool> {
        if !self.download_root_reachable() {
            return Ok(false);
        }
        let n = self.db.conn()?.execute(
            "UPDATE library_files SET missing_at = ?2, checked_at = ?2 WHERE dest = ?1 AND missing_at IS NULL",
            params![dest, now()],
        )?;
        if n > 0 {
            log::info!("{dest} is no longer in the download folder");
            let _ = self.app.emit("downloads-changed", ());
        }
        Ok(n > 0)
    }

    // ---- link resolution ------------------------------------------------------------------

    fn cache_link(
        &self,
        site: SiteId,
        url: &str,
        target: Option<&crate::links::LinkTarget>,
    ) -> Result<()> {
        self.db.conn()?.execute(
            "INSERT INTO link_cache (site, url, ok, target_site, service, creator_id, post_id, resolved_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(site, url) DO UPDATE SET ok = excluded.ok, target_site = excluded.target_site,
               service = excluded.service, creator_id = excluded.creator_id, post_id = excluded.post_id,
               resolved_at = excluded.resolved_at",
            params![
                site.as_str(),
                url,
                target.is_some(),
                target.map(|t| t.site.as_str()),
                target.map(|t| t.service.clone()),
                target.map(|t| t.creator_id.clone()),
                target.map(|t| t.post_id.clone()),
                now()
            ],
        )?;
        Ok(())
    }

    /// Resolve a link found in a post on `site` (by `creator_id`) to a post the
    /// app can open. Results, including misses, are cached; misses are
    /// retried after a few days in case the post gets archived later.
    pub async fn resolve_link(
        &self,
        site: SiteId,
        creator_id: &str,
        url: &str,
    ) -> Result<Option<crate::links::LinkTarget>> {
        use crate::links::{LinkTarget, SourceRef};
        const RETRY_MISSES_AFTER: i64 = 3 * 86400;
        type CachedLink = (
            bool,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
        );
        let cached: Option<CachedLink> = self
            .db
            .conn()?
            .query_row(
                "SELECT ok, target_site, service, creator_id, post_id, resolved_at FROM link_cache WHERE site = ?1 AND url = ?2",
                params![site.as_str(), url],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        if let Some((ok, ts, svc, cid, pid, at)) = cached {
            if ok {
                if let (Some(ts), Some(svc), Some(cid), Some(pid)) = (ts, svc, cid, pid) {
                    if let Ok(target_site) = SiteId::parse(&ts) {
                        return Ok(Some(LinkTarget {
                            site: target_site,
                            service: svc,
                            creator_id: cid,
                            post_id: pid,
                        }));
                    }
                }
            } else if now() - at < RETRY_MISSES_AFTER {
                return Ok(None);
            }
        }
        let Some(source) = crate::links::parse(url, &|s| self.http.host(s)) else {
            return Ok(None); // not a post link
        };
        let target = match source {
            SourceRef::Ours(t) => Some(t),
            SourceRef::Platform { service, post_id } => {
                if !site.services().contains(&service.as_str()) {
                    None
                } else {
                    // 1. Usually the creator linking to their own post.
                    let own = match site.family() {
                        Family::Kemono => {
                            kemono::post(&self.http, site, &service, creator_id, &post_id).await
                        }
                        Family::OnlyHaven => {
                            onlyhaven::post(&self.http, site, &service, creator_id, &post_id).await
                        }
                    };
                    if own.is_ok() {
                        Some(LinkTarget {
                            site,
                            service,
                            creator_id: creator_id.to_string(),
                            post_id,
                        })
                    } else if site.has_post_lookup() {
                        // 2. Someone else's post: ask the site who it belongs to.
                        kemono::lookup_post(&self.http, site, &service, &post_id)
                            .await
                            .ok()
                            .flatten()
                            .map(|cid| LinkTarget {
                                site,
                                service,
                                creator_id: cid,
                                post_id,
                            })
                    } else {
                        None
                    }
                }
            }
        };
        self.cache_link(site, url, target.as_ref())?;
        Ok(target)
    }

    /// Store links a site resolved itself (cum.st post detail).
    fn cache_site_links(&self, post: &Post) {
        for l in &post.links {
            let target = match (l.resolved, &l.service, &l.creator_id, &l.post_id) {
                (true, Some(svc), Some(cid), Some(pid)) => Some(crate::links::LinkTarget {
                    site: post.site,
                    service: svc.clone(),
                    creator_id: cid.clone(),
                    post_id: pid.clone(),
                }),
                _ => None,
            };
            let _ = self.cache_link(post.site, &l.url, target.as_ref());
        }
    }

    // ---- library browsing (everything downloaded) ------------------------------------

    /// Every creator with at least one downloaded file still on disk.
    /// `sort`: recent | name | size | files
    pub fn library_creators(
        &self,
        site: Option<SiteId>,
        q: &str,
        sort: &str,
    ) -> Result<Vec<LibraryCreator>> {
        let hydrus_clients = self.settings().hydrus.clients;
        let conn = self.db.conn()?;
        let mut st = conn.prepare(
            "SELECT site, service, creator_id, post_id, dest, size, quality IS NOT NULL, completed_at, sha256,
               missing_at IS NULL
             FROM library_files WHERE service <> 'booru' AND (?1 IS NULL OR site = ?1)",
        )?;
        #[derive(Default)]
        struct Acc {
            posts: HashSet<String>,
            files: i64,
            bytes: i64,
            lowq: i64,
            last: i64,
        }
        let mut acc: HashMap<(String, String, String), Acc> = HashMap::new();
        let rows = st.query_map([site.map(|s| s.as_str())], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, bool>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, bool>(9)?,
            ))
        })?;
        for row in rows {
            let (site, service, cid, post, _dest, size, lowq, at, sha, present) = row?;
            // On disk by the library's record; the folder isn't read.
            let len = match present {
                true => size.unwrap_or(0),
                false if sha
                    .as_deref()
                    .is_some_and(|h| crate::hydrus_store::known_in_hydrus_on(&conn, &hydrus_clients, h)) =>
                {
                    size.unwrap_or(0)
                }
                false => continue,
            };
            let a = acc.entry((site, service, cid)).or_default();
            a.posts.insert(post);
            a.files += 1;
            a.bytes += len;
            a.lowq += lowq as i64;
            a.last = a.last.max(at);
        }
        let q = q.trim().to_lowercase();
        let mut out = Vec::new();
        for ((site_s, service, cid), a) in acc {
            let Ok(site) = SiteId::parse(&site_s) else {
                continue;
            };
            let creator = match self.local_creator_on(&conn, site, &service, &cid)? {
                Some(c) => c,
                None => {
                    // Not in the creator index: name from the download records.
                    let name: Option<String> = conn
                        .query_row(
                            "SELECT creator_name FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3 LIMIT 1",
                            params![site_s, service, cid],
                            |r| r.get(0),
                        )
                        .optional()?;
                    let (avatar_url, banner_url) = self.creator_images(site, &service, &cid);
                    Creator {
                        site,
                        service: service.clone(),
                        id: cid.clone(),
                        name: name.unwrap_or_else(|| cid.clone()),
                        display_name: None,
                        avatar_url,
                        banner_url,
                        avatar_thumbhash: None,
                        indexed: 0,
                        updated: 0,
                        favorited: 0,
                        post_count: None,
                    }
                }
            };
            if !q.is_empty()
                && !creator.name.to_lowercase().contains(&q)
                && !creator
                    .display_name
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&q)
                && cid != q
            {
                continue;
            }
            out.push(LibraryCreator {
                followed: self.is_subscribed_on(&conn, site, &service, &cid)?,
                posts: a.posts.len() as i64,
                files: a.files,
                bytes: a.bytes,
                lowq_files: a.lowq,
                last_download: a.last,
                creator,
            });
        }
        match sort {
            "name" => out.sort_by_key(|c| {
                c.creator
                    .display_name
                    .clone()
                    .unwrap_or(c.creator.name.clone())
                    .to_lowercase()
            }),
            "size" => out.sort_by_key(|c| std::cmp::Reverse(c.bytes)),
            "files" => out.sort_by_key(|c| std::cmp::Reverse(c.files)),
            _ => out.sort_by_key(|c| std::cmp::Reverse(c.last_download)),
        }
        Ok(out)
    }

    /// Downloaded posts matching the Downloaded page's filters, in its order.
    pub fn library_search(
        &self,
        q: &LibraryQuery,
        offset: i64,
        limit: i64,
    ) -> Result<Page<LibraryPost>> {
        let conn = self.db.conn()?;
        // "booru:<key>": that booru's downloads (of any creator).
        let booru_key = q.site.as_deref().and_then(|s| s.strip_prefix("booru:"));
        let booru = booru_key.map(|key| format!("booru-{key}-%"));
        let split_gifs = q.boorus == "only" || booru_key.is_some();
        let site = match booru {
            Some(_) => None,
            None => q.site.as_deref().map(SiteId::parse).transpose()?,
        };
        let search = q.q.trim();
        let mismatch_search = search.eq_ignore_ascii_case(crate::boorus::HASH_MISMATCH_TAG)
            || search.eq_ignore_ascii_case("booru_md5_mismatch")
            || search.eq_ignore_ascii_case("booru md5 mismatch");
        let words: Vec<String> = if mismatch_search {
            Vec::new()
        } else {
            search.split_whitespace().take(12).map(str::to_lowercase).collect()
        };
        let include: HashSet<&str> = q.include.iter().map(String::as_str).collect();
        let exclude: HashSet<&str> = q.exclude.iter().map(String::as_str).collect();
        // The rest of a post (its stored data, files on disk, booru card) is
        // read for the page shown only, unless a filter or the order needs
        // it for every post.
        let full = mismatch_search
            || !words.is_empty()
            || !q.kinds.is_empty()
            || !q.hydrus.is_empty()
            || matches!(q.sort.as_str(), "size" | "duration");
        // Scrolling asks for one page after another: a list of posts in full
        // is kept for a minute, and dropped once a download finishes or a
        // file changes.
        let version: (i64, i64, i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(MAX(id), 0), COALESCE(MAX(completed_at), 0), COALESCE(SUM(missing_at IS NOT NULL), 0)
             FROM library_files",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        // A booru can learn about a file without a download changing. Give site
        // filters their own version so old cached lists don't hide new matches.
        let source_version: Option<(i64, i64)> = booru_key
            .filter(|_| !mismatch_search)
            .map(|key| {
                conn.query_row(
                    "SELECT COUNT(*), COALESCE(MAX(fetched_at), 0) FROM booru_posts WHERE booru = ?1",
                    [key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .transpose()?;
        let cache_key = match source_version {
            Some(version) => format!("{q:?} source-v2 {version:?}"),
            None => format!("{q:?}"),
        };
        // The sorted list (without the posts in full) reads the library's
        // files and posts and the downloads: kept, also in the database,
        // until any of them changes.
        let list_sig = if full {
            String::new()
        } else {
            let lp: (i64, i64, i64) = conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(file_count), 0), COALESCE(MAX(updated_at), 0) FROM library_posts",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let dl: (i64, i64, i64, i64) = conn.query_row(
                "SELECT COUNT(*), COALESCE(MAX(id), 0),
                        COALESCE(SUM(status IN ('queued', 'active', 'paused')), 0), COALESCE(SUM(status = 'failed'), 0)
                 FROM downloads",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            // Sorted by post date: the posts' dates too.
            let posts: i64 = if q.sort == "published" {
                conn.query_row("SELECT COALESCE(SUM(gen), 0) FROM posts_gen", [], |r| r.get(0))?
            } else {
                0
            };
            format!("{version:?} {lp:?} {dl:?} {posts}")
        };
        let mut kept = (!full)
            .then(|| {
                LIBRARY_PAGES
                    .lock()
                    .iter()
                    .find(|c| c.0 == cache_key && c.1 == list_sig)
                    .map(|c| c.3.clone())
            })
            .flatten();
        if kept.is_none() && !full {
            let saved: Option<String> = conn
                .query_row(
                    "SELECT list FROM library_lists WHERE query = ?1 AND sig = ?2",
                    params![cache_key, list_sig],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(list) = saved.and_then(|l| serde_json::from_str::<Vec<SavedCand>>(&l).ok()) {
                let list: Vec<LibraryCand> = list.into_iter().map(Into::into).collect();
                keep_library_list(&mut LIBRARY_PAGES.lock(), (cache_key.clone(), list_sig.clone(), crate::db::now(), list.clone()), 6);
                kept = Some(list);
            }
        }
        // The mismatch status can change as the booru index fills without
        // the library file counts changing.
        if let Some(kept) = (full && !mismatch_search)
            .then(|| {
                LIBRARY_FULL
            .lock()
            .iter()
            .find(|c| c.0 == cache_key && c.1 == version && crate::db::now() - c.2 < 60)
            .map(|c| c.3.clone())
            })
            .flatten()
        {
            let total = kept.len() as i64;
            let items: Vec<LibraryPost> = kept.into_iter().skip(offset.max(0) as usize).take(limit.max(0) as usize).collect();
            return Ok(Page {
                has_more: offset + (items.len() as i64) < total,
                offset,
                next_offset: offset + items.len() as i64,
                total: Some(total),
                items,
            });
        }
        let cands = match kept {
            Some(c) => c,
            None => {
            let mut st = conn.prepare(
                "SELECT l.site, l.service, l.creator_id, l.post_id, MAX(l.completed_at) AS last,
                        MAX(d.post_title), MAX(d.creator_name)
                 FROM library_files l
                 LEFT JOIN downloads d ON d.dest = l.dest
                 WHERE (?1 IS NULL OR (l.site = ?1 AND l.post_id NOT LIKE 'booru-%'))
                   AND (?2 IS NULL OR l.post_id LIKE ?2 OR (
                       l.post_id LIKE 'booru-%' AND l.missing_at IS NULL AND (
                           EXISTS (SELECT 1 FROM booru_posts bp
                                   WHERE bp.booru = ?4 AND bp.md5 = lower(l.md5))
                           OR EXISTS (SELECT 1 FROM booru_posts bp
                                      WHERE bp.booru = ?4 AND bp.sha256 = lower(l.sha256))
                       )
                       AND NOT EXISTS (
                           SELECT 1 FROM library_files direct
                           WHERE direct.missing_at IS NULL AND direct.post_id LIKE ?2
                             AND (direct.md5 = lower(l.md5) OR direct.sha256 = lower(l.sha256))
                       )
                   ))
                   AND (?3 = '' OR (?3 = 'no' AND l.post_id NOT LIKE 'booru-%') OR (?3 = 'only' AND l.post_id LIKE 'booru-%'))
                   AND (NOT ?5 OR EXISTS (
                       SELECT 1 FROM booru_posts mismatch WHERE mismatch.sha256 = l.sha256 AND mismatch.md5 != l.md5
                   ))
                 GROUP BY l.site, l.service, l.creator_id, l.post_id",
            )?;
            let rows: Vec<(
                String,
                String,
                String,
                String,
                i64,
                Option<String>,
                Option<String>,
            )> = st
                .query_map(params![site.map(|s| s.as_str()), booru, q.boorus.as_str(), booru_key, mismatch_search], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                })?
                .collect::<std::result::Result<_, _>>()?;
            // The posts with downloaded files that pass the cheap filters.
            let mut cands = Vec::new();
            for (site_s, service, cid, pid, last, title, cname) in rows {
                let Ok(site) = SiteId::parse(&site_s) else {
                    continue;
                };
                let key = format!("{site_s}:{service}:{cid}");
                if (!include.is_empty() && !include.contains(key.as_str()))
                    || exclude.contains(key.as_str())
                {
                    continue;
                }
                let Some(state) = self
                    .post_download_states_on(&conn, site, &service, &cid, std::slice::from_ref(&pid))?
                    .into_iter()
                    .next()
                    .filter(|s| s.done > 0)
                else {
                    continue;
                };
                match q.state.as_str() {
                    "complete" if !matches!(state.state, "complete" | "lowq") => continue,
                    "partial" if state.state != "partial" => continue,
                    _ => {}
                }
                if q.min_files.is_some_and(|m| state.done < m)
                    || q.max_files.is_some_and(|m| state.done > m)
                {
                    continue;
                }
                cands.push((site, service, cid, pid, last, title, cname, state));
            }
        if !full {
            // Newest download first (or by file count, or post date).
            let mut dates: HashMap<(SiteId, String, String, String), i64> = HashMap::new();
            if q.sort == "published" {
                let mut st = conn.prepare_cached(
                    "SELECT published FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND id = ?4",
                )?;
                for c in &cands {
                    let d: i64 = st
                        .query_row(params![c.0.as_str(), c.1, c.2, c.3], |r| r.get(0))
                        .optional()?
                        .unwrap_or(0);
                    dates.insert((c.0, c.1.clone(), c.2.clone(), c.3.clone()), d);
                }
            }
            let date = |c: &LibraryCand| dates.get(&(c.0, c.1.clone(), c.2.clone(), c.3.clone())).copied().unwrap_or(0);
            cands.sort_by(|a, b| {
                let o = match q.sort.as_str() {
                    "files" => a.7.done.cmp(&b.7.done),
                    "published" => date(a).cmp(&date(b)),
                    _ => a.4.cmp(&b.4),
                };
                let o = if q.asc { o } else { o.reverse() };
                o.then_with(|| b.4.cmp(&a.4))
            });
            keep_library_list(&mut LIBRARY_PAGES.lock(), (cache_key.clone(), list_sig.clone(), crate::db::now(), cands.clone()), 6);
            let saved: Vec<SavedCand> = cands.iter().map(Into::into).collect();
            if let Ok(list) = serde_json::to_string(&saved) {
                conn.execute(
                    "INSERT INTO library_lists (query, sig, list, saved_at) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT DO UPDATE SET sig = excluded.sig, list = excluded.list, saved_at = excluded.saved_at",
                    params![cache_key, list_sig, list, crate::db::now()],
                )?;
                // The eight most recently used filters are kept.
                conn.execute(
                    "DELETE FROM library_lists WHERE query NOT IN
                       (SELECT query FROM library_lists ORDER BY saved_at DESC LIMIT 8)",
                    [],
                )?;
            }
        }
        cands
            }
        };
        let build = |(site, service, cid, pid, last, title, cname, state): (SiteId, String, String, String, i64, Option<String>, Option<String>, PostDownloadState)|
         -> Result<Option<(LibraryPost, i64, Option<i64>)>> {
            let local = self.library_for_post(&conn, site, &service, &cid, &pid)?;
            match q.hydrus.as_str() {
                "in" if !local.iter().any(|l| l.in_hydrus) => return Ok(None),
                "out" if local.iter().all(|l| l.in_hydrus) => return Ok(None),
                _ => {}
            }
            if !q.kinds.is_empty() {
                let has = local.iter().any(|l| {
                    let k = match MediaKind::from_name(&l.name) {
                        MediaKind::Video => "video",
                        MediaKind::Image if split_gifs && l.name.rsplit_once('.')
                            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("gif")) => "gif",
                        MediaKind::Image => "image",
                        MediaKind::Archive => "archive",
                        _ => "other",
                    };
                    q.kinds.iter().any(|w| w == k)
                });
                if !has {
                    return Ok(None);
                }
            }
            let mut post =
                Self::cached_post_on(&conn, site, &service, &cid, &pid)?.unwrap_or_else(|| Post {
                    site,
                    service: service.clone(),
                    creator_id: cid.clone(),
                    creator_name: None,
                    id: pid.clone(),
                    title: title.clone().unwrap_or_default(),
                    text: String::new(),
                    html: None,
                    published: 0,
                    added: 0,
                    edited: None,
                    files: vec![],
                    tags: vec![],
                    is_detail: false,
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
                });
            if post.creator_name.is_none() {
                post.creator_name = self
                    .local_creator_on(&conn, site, &service, &cid)?
                    .map(|c| c.display_name.unwrap_or(c.name))
                    .or(cname);
            }
            let booru = crate::boorus::booru_card(&conn, site, &service, &cid, &pid).map(|(card, title, tags)| {
                post.title = title;
                post.tags = tags;
                card
            });
            if mismatch_search || !full {
                let mismatch = local.iter().any(|f| crate::boorus::stored_hash_mismatch(&conn, f.id));
                if mismatch_search && !mismatch { return Ok(None); }
                if mismatch { post.tags.push(crate::boorus::HASH_MISMATCH_TAG.into()); }
            }
            if !words.is_empty() {
                let hay = format!(
                    "{}\n{}\n{}\n{}\n{}",
                    post.title,
                    post.text,
                    post.tags.join(" "),
                    post.creator_name.as_deref().unwrap_or(""),
                    post.id
                )
                .to_lowercase();
                let mut hay = hay;
                if let Some(key) = booru_key.filter(|_| !words.iter().all(|w| hay.contains(w.as_str()))) {
                    let mut st = conn.prepare_cached(
                        "SELECT (SELECT tags FROM booru_post_tags_read t WHERE t.booru = bp.booru AND t.post_id = bp.post_id) FROM library_files l
                         JOIN booru_posts bp ON bp.booru = ?5
                           AND (bp.md5 = lower(l.md5) OR bp.sha256 = lower(l.sha256))
                         WHERE l.site = ?1 AND l.service = ?2 AND l.creator_id = ?3
                           AND l.post_id = ?4 AND l.missing_at IS NULL",
                    )?;
                    let tags = st.query_map(params![site.as_str(), service, cid, pid, key], |r| {
                        r.get::<_, Option<String>>(0)
                    })?;
                    for tags in tags {
                        if let Some(tags) = tags?.and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok()) {
                            hay.push('\n');
                            hay.push_str(&tags.join(" ").to_lowercase());
                        }
                    }
                }
                if !words.iter().all(|w| hay.contains(w.as_str())) {
                    return Ok(None);
                }
            }
            let bytes = local.iter().filter_map(|l| l.size).sum();
            let longest = post
                .files
                .iter()
                .filter(|f| f.kind == MediaKind::Video)
                .filter_map(|f| f.duration_ms)
                .max();
            let done = state.done;
            Ok(Some((
                LibraryPost {
                    post,
                    state: Some(state),
                    last_download: last,
                    bytes,
                    booru,
                },
                done,
                longest,
            )))
                };
        if !full {
            // Sorted above: the page only.
            let total = cands.len() as i64;
            let mut items = Vec::new();
            for c in cands.into_iter().skip(offset.max(0) as usize).take(limit.max(0) as usize) {
                if let Some((p, _, _)) = build(c)? {
                    items.push(p);
                }
            }
            return Ok(Page {
                has_more: offset + (items.len() as i64) < total,
                offset,
                next_offset: offset + items.len() as i64,
                total: Some(total),
                items,
            });
        }
        let mut found: Vec<(LibraryPost, i64, Option<i64>)> = Vec::new();
        for c in cands {
            if let Some(f) = build(c)? {
                found.push(f);
            }
        }
        // Newest/largest first, unless ascending. Unknown durations go last
        // either way.
        found.sort_by(|a, b| {
            let o = match q.sort.as_str() {
                "published" => a.0.post.best_date().cmp(&b.0.post.best_date()),
                "size" => a.0.bytes.cmp(&b.0.bytes),
                "files" => a.1.cmp(&b.1),
                "duration" => match (a.2, b.2) {
                    (Some(x), Some(y)) => x.cmp(&y),
                    (Some(_), None) => return std::cmp::Ordering::Less,
                    (None, Some(_)) => return std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                },
                _ => a.0.last_download.cmp(&b.0.last_download),
            };
            let o = if q.asc { o } else { o.reverse() };
            o.then_with(|| b.0.last_download.cmp(&a.0.last_download))
        });
        let all: Vec<LibraryPost> = found.into_iter().map(|f| f.0).collect();
        let total = all.len() as i64;
        let items: Vec<LibraryPost> = all.iter().skip(offset.max(0) as usize).take(limit.max(0) as usize).cloned().collect();
        if !mismatch_search {
            keep_library_list(&mut LIBRARY_FULL.lock(), (cache_key, version, crate::db::now(), all), 2);
        }
        Ok(Page {
            has_more: offset + (items.len() as i64) < total,
            offset,
            next_offset: offset + items.len() as i64,
            total: Some(total),
            items,
        })
    }

    /// Downloaded posts, optionally for one creator (`(service, creator_id)`).
    /// `sort`: "downloaded" (newest download first) or "published" (newest post first).
    pub fn library_posts_filtered(
        &self,
        site: Option<SiteId>,
        creator: Option<(&str, &str)>,
        q: &str,
        sort: &str,
        offset: i64,
        limit: i64,
    ) -> Result<Page<LibraryPost>> {
        let conn = self.db.conn()?;
        let q = q.trim().to_lowercase();
        let order = if sort == "published" {
            "COALESCE(MAX(p.published), 0) DESC, last DESC"
        } else {
            "last DESC"
        };
        let mut st = conn.prepare(&format!(
            "SELECT l.site, l.service, l.creator_id, l.post_id, MAX(l.completed_at) AS last,
                    MAX(d.post_title), MAX(d.creator_name)
             FROM library_files l
             LEFT JOIN downloads d ON d.dest = l.dest
             LEFT JOIN posts p ON p.site = l.site AND p.service = l.service AND p.creator_id = l.creator_id AND p.id = l.post_id
             WHERE (?1 IS NULL OR l.site = ?1) AND (?2 IS NULL OR l.service = ?2) AND (?3 IS NULL OR l.creator_id = ?3)
             GROUP BY l.site, l.service, l.creator_id, l.post_id
             ORDER BY {order}"
        ))?;
        let (svc, cid) = match creator {
            Some((s, c)) => (Some(s), Some(c)),
            None => (None, None),
        };
        let rows = st.query_map(params![site.map(|s| s.as_str()), svc, cid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })?;
        let mut all = Vec::new();
        for row in rows {
            all.push(row?);
        }
        let mut items = Vec::new();
        let mut matched = 0i64;
        for (site_s, service, cid, pid, last, title, cname) in all {
            let Ok(site) = SiteId::parse(&site_s) else {
                continue;
            };
            let state = self
                .post_download_states_on(&conn, site, &service, &cid, std::slice::from_ref(&pid))?
                .into_iter()
                .next();
            // Only posts that still have something on disk.
            if state.as_ref().is_none_or(|s| s.done == 0) {
                continue;
            }
            let mut post = match Self::cached_post_on(&conn, site, &service, &cid, &pid)? {
                Some(p) => p,
                None => Post {
                    site,
                    service: service.clone(),
                    creator_id: cid.clone(),
                    creator_name: None,
                    id: pid.clone(),
                    title: title.clone().unwrap_or_default(),
                    text: String::new(),
                    html: None,
                    published: 0,
                    added: 0,
                    edited: None,
                    files: vec![],
                    tags: vec![],
                    is_detail: false,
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
                },
            };
            if post.creator_name.is_none() {
                post.creator_name = self
                    .local_creator_on(&conn, site, &service, &cid)?
                    .map(|c| c.display_name.unwrap_or(c.name))
                    .or(cname.clone());
            }
            let booru = crate::boorus::booru_card(&conn, site, &service, &cid, &pid).map(|(card, title, tags)| {
                post.title = title;
                post.tags = tags;
                card
            });
            if !q.is_empty()
                && !post.title.to_lowercase().contains(&q)
                && !post
                    .creator_name
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&q)
            {
                continue;
            }
            matched += 1;
            if matched <= offset || items.len() as i64 >= limit {
                continue;
            }
            items.push(LibraryPost {
                post,
                state,
                last_download: last,
                bytes: 0,
                booru,
            });
        }
        Ok(Page {
            has_more: offset + (items.len() as i64) < matched,
            offset,
            next_offset: offset + items.len() as i64,
            total: Some(matched),
            items,
        })
    }

    /// Followed creators plus every creator with downloaded files, with stats.
    pub fn managed_creators(&self) -> Result<Vec<ManagedCreator>> {
        // Stats not kept yet are filled in afterwards (in the app; tests
        // and tools without it wait for them).
        let lazy = tauri::Manager::try_state::<Arc<Core>>(&self.app).map(|c| c.inner().clone());
        let subs = self.subscriptions()?;
        let mut keys: Vec<(SiteId, String, String)> = subs
            .iter()
            .filter(|s| s.service != "booru")
            .map(|s| (s.site, s.service.clone(), s.creator_id.clone()))
            .collect();
        let mut seen: HashSet<(SiteId, String, String)> = keys.iter().cloned().collect();
        {
            let conn = self.db.conn()?;
            let mut st =
                conn.prepare(
                // Most files first: of a creator downloaded from several
                // sites, that site's copy heads the row.
                "SELECT site, service, creator_id FROM library_files WHERE service <> 'booru' GROUP BY 1, 2, 3 ORDER BY COUNT(*) DESC",
            )?;
            for row in st.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })? {
                let (site, service, id) = row?;
                if let Ok(site) = SiteId::parse(&site) {
                    let k = (site, service, id);
                    if seen.insert(k.clone()) {
                        keys.push(k);
                    }
                }
            }
            // Followed on the boorus only.
            let mut st = conn.prepare("SELECT site, service, creator_id FROM booru_follows WHERE service <> 'booru' ORDER BY followed_at")?;
            for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
                let (site, service, id) = row?;
                if let Ok(site) = SiteId::parse(&site) {
                    let k = (site, service, id);
                    if seen.insert(k.clone()) {
                        keys.push(k);
                    }
                }
            }
        }
        let booru_followed: HashSet<(String, String)> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare("SELECT service, creator_id FROM booru_follows")?;
            let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<std::result::Result<_, _>>()?;
            rows
        };
        let with_boorus: HashSet<(String, String)> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare("SELECT DISTINCT service, creator_id FROM booru_creators WHERE search IS NOT NULL")?;
            let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<std::result::Result<_, _>>()?;
            rows
        };
        // One row per creator: the same creator on other sites (as matched
        // in `creator_links`) joins the row of whichever comes first
        // (followed before downloaded-only).
        let mut grouped: HashSet<(SiteId, String, String)> = HashSet::new();
        let mut groups: Vec<(String, Vec<(SiteId, String)>)> = Vec::new();
        {
            let conn = self.db.conn()?;
            let mut links = conn.prepare_cached(
                "SELECT other_site, other_id FROM creator_links
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND other_id IS NOT NULL",
            )?;
            let settings = self.settings();
            for (site, service, id) in &keys {
                if grouped.contains(&(*site, service.clone(), id.clone())) {
                    continue;
                }
                let mut members = Vec::new();
                let mut todo = vec![(*site, id.clone())];
                while let Some((s, cid)) = todo.pop() {
                    if !grouped.insert((s, service.clone(), cid.clone())) {
                        continue;
                    }
                    let next: Vec<(String, String)> = links
                        .query_map(params![s.as_str(), service, cid], |r| {
                            Ok((r.get(0)?, r.get(1)?))
                        })?
                        .filter_map(|r| r.ok())
                        .collect();
                    members.push((s, cid));
                    for (o, oid) in next {
                        if let Ok(o) = SiteId::parse(&o) {
                            if settings.site_enabled(o)
                                || seen.contains(&(o, service.clone(), oid.clone()))
                            {
                                todo.push((o, oid));
                            }
                        }
                    }
                }
                groups.push((service.clone(), members));
            }
        }
        let mut out = Vec::new();
        let mut pending = Vec::new();
        for (service, members) in groups {
            let (site, id) = members[0].clone();
            let stats = if lazy.is_some() {
                self.group_stats_or_pending(&service, &members)?
            } else {
                self.group_stats(&service, &members)?
            };
            if stats.pending {
                pending.push((service.clone(), members.clone()));
            }
            let subscriptions: Vec<Subscription> = subs
                .iter()
                .filter(|s| {
                    s.service == service
                        && members
                            .iter()
                            .any(|(ms, mid)| *ms == s.site && *mid == s.creator_id)
                })
                .cloned()
                .collect();
            let subscription = subscriptions
                .iter()
                .find(|s| s.site == site && s.creator_id == id)
                .cloned();
            let booru_followed = members.iter().any(|(_, cid)| booru_followed.contains(&(service.clone(), cid.clone())));
            // Library-only creators must still have something on disk.
            if subscriptions.is_empty() && stats.files_on_disk == 0 && !booru_followed {
                continue;
            }
            let boorus = if with_boorus.contains(&(service.clone(), id.clone())) {
                self.creator_boorus(&service, &id)?.into_iter().filter(|r| r.search.is_some()).collect()
            } else {
                Vec::new()
            };
            let account_group: Option<String> = self
                .db
                .conn()?
                .query_row(
                    "SELECT grp FROM account_groups WHERE service = ?1 AND creator_id = ?2",
                    params![service, id],
                    |r| r.get(0),
                )
                .optional()?;
            let sites = members
                .iter()
                .map(|(s, cid)| CreatorSite {
                    site: *s,
                    creator_id: cid.clone(),
                    followed: subscriptions
                        .iter()
                        .any(|x| x.site == *s && x.creator_id == *cid),
                    favorited: false,
                })
                .collect();
            let local = self.local_creator(site, &service, &id)?;
            let name = match (subscriptions.first(), &local) {
                (Some(s), _) => s.name.clone(),
                (None, Some(c)) => c.display_name.clone().unwrap_or(c.name.clone()),
                (None, None) => self
                    .db
                    .conn()?
                    .query_row(
                        "SELECT creator_name FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3 LIMIT 1",
                        params![site.as_str(), service, id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or_else(|| id.clone()),
            };
            // The face from the site that updated the creator last (each
            // site serves the creator's current picture at a fixed address).
            let fresh = self.freshest_copy(&self.db.conn()?, &service, &members)?;
            let (avatar_url, avatar_thumbhash) = match fresh {
                Some(c) => (c.avatar_url, c.avatar_thumbhash),
                None => (
                    self.creator_images(site, &service, &id).0,
                    local.and_then(|c| c.avatar_thumbhash),
                ),
            };
            out.push(ManagedCreator {
                avatar_url,
                avatar_thumbhash,
                site,
                service,
                creator_id: id,
                name,
                subscription,
                stats,
                sites,
                subscriptions,
                account_group,
                boorus,
                booru_followed,
            });
        }
        if let Some(core) = lazy {
            core.fill_pending_stats(pending);
        }
        Ok(out)
    }

    // ---- creator stats ------------------------------------------------------------

    pub fn creator_stats(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<CreatorStats> {
        self.group_stats(service, &[(site, creator_id.to_string())])
    }

    /// Stats of one creator on several sites (`members`, the first named in
    /// the result): a post the sites share counts once, with its fullest
    /// copy; files on disk from any of the sites count towards it.
    pub fn group_stats(&self, service: &str, members: &[(SiteId, String)]) -> Result<CreatorStats> {
        let conn = self.db.conn()?;
        let (sig, kept) = self.group_stats_kept(&conn, service, members)?;
        if let Some(st) = kept {
            return Ok(st);
        }
        let st = self.group_stats_fresh(&conn, service, members)?;
        // These stats are already computed; don't make a page wait ten
        // seconds to save a disposable memo while another writer is active.
        conn.busy_timeout(std::time::Duration::ZERO)?;
        let saved = conn.execute(
            "INSERT INTO group_stats (service, members, sig, stats, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT DO UPDATE SET sig = excluded.sig, stats = excluded.stats, updated_at = excluded.updated_at",
            params![
                service,
                group_members_key(members),
                serde_json::to_string(&sig).unwrap_or_default(),
                serde_json::to_string(&st).unwrap_or_default(),
                crate::db::now()
            ],
        );
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        if let Err(e) = saved {
            if !crate::db::is_busy(&e) {
                log::warn!("could not save calculated creator stats: {e}");
            }
        }
        let mut kept = self.group_stats_kept.lock();
        if kept.len() > 4096 {
            kept.clear();
        }
        kept.insert((service.to_string(), members.to_vec()), (sig, st.clone()));
        Ok(st)
    }

    /// The group's stats if kept and still current, else a stand-in with
    /// what's cheap to know (`pending`).
    fn group_stats_or_pending(&self, service: &str, members: &[(SiteId, String)]) -> Result<CreatorStats> {
        let conn = self.db.conn()?;
        let (sig, kept) = self.group_stats_kept(&conn, service, members)?;
        if let Some(st) = kept {
            return Ok(st);
        }
        let (site0, id0) = members.first().cloned().ok_or_else(|| Error::other("no creator"))?;
        Ok(CreatorStats {
            site: site0.as_str().into(),
            service: service.into(),
            creator_id: id0,
            post_count: sig.iter().filter_map(|s| s.4.and_then(|c| c.0)).max(),
            posts_known: sig.iter().map(|s| s.1).max().unwrap_or(0),
            disk_bytes: sig.iter().map(|s| s.2[4]).sum(),
            files_on_disk: sig.iter().map(|s| s.2[0] - s.2[3]).sum(),
            pending: true,
            ..Default::default()
        })
    }

    /// Reading every stored post's files is slow for big creators, so a
    /// group's stats are kept until a member's posts, files or record change.
    fn group_stats_kept(
        &self,
        conn: &crate::db::Conn,
        service: &str,
        members: &[(SiteId, String)],
    ) -> Result<(Vec<MemberSig>, Option<CreatorStats>)> {
        let mut sig: Vec<MemberSig> = Vec::with_capacity(members.len());
        {
            let mut posts = conn.prepare_cached(
                "SELECT COUNT(*) FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
            )?;
            let mut files = conn.prepare_cached(
                "SELECT COUNT(*), COALESCE(MAX(id), 0), COALESCE(MAX(completed_at), 0),
                        COALESCE(SUM(missing_at IS NOT NULL), 0), COALESCE(SUM(size), 0)
                 FROM library_files WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
            )?;
            let mut gen = conn.prepare_cached(
                "SELECT gen FROM posts_gen WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
            )?;
            let mut lposts = conn.prepare_cached(
                "SELECT COUNT(*), COALESCE(SUM(file_count), 0), COALESCE(MAX(updated_at), 0)
                 FROM library_posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
            )?;
            for (site, creator_id) in members {
                let key = params![site.as_str(), service, creator_id];
                let changed: i64 = gen.query_row(key, |r| r.get(0)).optional()?.unwrap_or(0);
                let n: i64 = posts.query_row(key, |r| r.get(0))?;
                let f = files.query_row(key, |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?]))?;
                let l = lposts.query_row(key, |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?]))?;
                let c = self
                    .local_creator_on(conn, *site, service, creator_id)?
                    .map(|c| (c.post_count, c.updated));
                sig.push((changed, n, f, l, c));
            }
        }
        let key = (service.to_string(), members.to_vec());
        let mut kept = self
            .group_stats_kept
            .lock()
            .get(&key)
            .filter(|(s, _)| *s == sig)
            .map(|(_, st)| st.clone());
        if kept.is_none() {
            // Saved by an earlier run.
            let saved: Option<(String, String)> = conn
                .query_row(
                    "SELECT sig, stats FROM group_stats WHERE service = ?1 AND members = ?2",
                    params![service, group_members_key(members)],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((s, st)) = saved {
                if serde_json::from_str::<Vec<MemberSig>>(&s).ok().as_ref() == Some(&sig) {
                    if let Ok(st) = serde_json::from_str::<CreatorStats>(&st) {
                        self.group_stats_kept.lock().insert(key, (sig.clone(), st.clone()));
                        kept = Some(st);
                    }
                }
            }
        }
        Ok((sig, kept))
    }

    /// Works out the stats My creators left pending, one group at a time,
    /// then tells the page.
    fn fill_pending_stats(self: &Arc<Self>, groups: Vec<(String, Vec<(SiteId, String)>)>) {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        if groups.is_empty() || RUNNING.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let core = self.clone();
        std::thread::spawn(move || {
            let t = std::time::Instant::now();
            for (service, members) in &groups {
                if let Err(e) = core.group_stats(service, members) {
                    log::warn!("creator stats for {service}: {e}");
                }
            }
            log::info!("My creators: worked out {} creators' stats in {:?}", groups.len(), t.elapsed());
            RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
            let _ = core.app.emit("creator-stats-ready", ());
        });
    }

    fn group_stats_fresh(
        &self,
        conn: &crate::db::Conn,
        service: &str,
        members: &[(SiteId, String)],
    ) -> Result<CreatorStats> {
        let (site0, id0) = members
            .first()
            .cloned()
            .ok_or_else(|| Error::other("no creator"))?;
        let mut st = CreatorStats {
            site: site0.as_str().into(),
            service: service.into(),
            creator_id: id0,
            ..Default::default()
        };
        // Per post: its files (kind, size) in the fullest copy, and the
        // number of files it should have.
        let mut files: HashMap<String, PostFileKinds> = HashMap::new();
        let mut per_post: HashMap<String, i64> = HashMap::new();
        let mut latest = 0i64;
        let mut fallback_latest = 0i64;
        let mut kinds = conn.prepare_cached(
            "SELECT p.id, json_extract(f.value, '$.kind'), json_extract(f.value, '$.size')
             FROM posts p, json_each(p.data, '$.files') f
             WHERE p.site = ?1 AND p.service = ?2 AND p.creator_id = ?3",
        )?;
        let mut counts = conn.prepare_cached(
            "SELECT p.id, COALESCE(lp.file_count, json_array_length(p.data, '$.files')), p.published
             FROM posts p LEFT JOIN library_posts lp
               ON lp.site = p.site AND lp.service = p.service AND lp.creator_id = p.creator_id AND lp.post_id = p.id
             WHERE p.site = ?1 AND p.service = ?2 AND p.creator_id = ?3",
        )?;
        let mut lib = conn.prepare_cached(
            "SELECT post_id, dest, size, quality IS NOT NULL FROM library_files
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND missing_at IS NULL",
        )?;
        let mut on_disk: HashMap<String, i64> = HashMap::new();
        let mut seen_dest: HashSet<String> = HashSet::new();
        for (site, creator_id) in members {
            let key = params![site.as_str(), service, creator_id];
            if let Some(c) = self.local_creator_on(conn, *site, service, creator_id)? {
                st.post_count = st.post_count.max(c.post_count);
                fallback_latest = fallback_latest.max(c.updated);
            }
            let mut copy: HashMap<String, PostFileKinds> = HashMap::new();
            for row in kinds.query_map(key, |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            })? {
                let (id, kind, size) = row?;
                copy.entry(id).or_default().push((kind, size));
            }
            for (id, list) in copy {
                let have = files.entry(id).or_default();
                if list.len() > have.len() {
                    *have = list;
                }
            }
            for row in counts.query_map(key, |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })? {
                let (id, n, published) = row?;
                latest = latest.max(published);
                let e = per_post.entry(id).or_default();
                *e = (*e).max(n);
            }
            // What's actually on disk.
            for row in lib.query_map(key, |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            })? {
                let (post_id, dest, size, lowq) = row?;
                if !seen_dest.insert(dest.clone()) {
                    continue;
                }
                // On disk by the library's record; the folder isn't read.
                st.disk_bytes += size.unwrap_or(0).max(0);
                st.files_on_disk += 1;
                if lowq {
                    // On disk, but the post isn't "fully downloaded" until the original is.
                    st.lowq_files += 1;
                    on_disk.entry(post_id).or_default();
                } else {
                    *on_disk.entry(post_id).or_default() += 1;
                }
            }
        }
        st.posts_known = per_post.len() as i64;
        st.latest_post = if latest > 0 { latest } else { fallback_latest };
        // Files by kind, with sizes where the site gives them.
        for list in files.values() {
            for (kind, size) in list {
                match kind.as_deref() {
                    Some("image") => st.images += 1,
                    Some("video") => st.videos += 1,
                    _ => st.other_files += 1,
                }
                st.total_files += 1;
                if let Some(sz) = size {
                    st.total_bytes += sz;
                    st.sized_files += 1;
                }
            }
        }
        for (id, files) in &per_post {
            if *files == 0 {
                continue;
            }
            st.posts_with_files += 1;
            match on_disk.get(id).copied() {
                Some(n) if n >= *files => st.complete_posts += 1,
                Some(_) => st.partial_posts += 1,
                None => {}
            }
        }
        Ok(st)
    }

    /// Fetch a creator's whole post list into the cache (for complete stats).
    pub fn refresh_creator_posts(
        self: &Arc<Self>,
        site: SiteId,
        service: String,
        creator_id: String,
    ) {
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            let name = me.creator_name(site, &service, &creator_id).await;
            let key = format!("refresh:{}:{}:{}", site.as_str(), service, creator_id);
            let r = me
                .all_creator_posts(site, &service, &creator_id, Some(0), |n| {
                    me.emit_job(
                        "refresh",
                        key.clone(),
                        format!("{name}: reading post list ({n})…"),
                        false,
                    )
                })
                .await;
            match r {
                Ok(p) => me.emit_job(
                    "refresh",
                    key,
                    format!("{name}: {} posts cached", p.len()),
                    true,
                ),
                Err(e) => me.emit_job("refresh", key, format!("{name}: {e}"), true),
            }
            let _ = me.app.emit("subscriptions-changed", ());
        });
    }

    /// Re-read every listed post's detail, even if already cached/handled.
    /// A merged view covers the same enabled mirrors as Download all.
    pub fn force_refresh_creator_posts(
        self: &Arc<Self>,
        site: SiteId,
        service: String,
        creator_id: String,
        merged: bool,
    ) -> Result<()> {
        if self.http.network.is_paused() {
            return Err(Error::NetworkPaused);
        }
        let copies = if merged {
            self.creator_copies(site, &service, &creator_id)
        } else {
            vec![(site, creator_id.clone())]
        };
        let keys: Vec<String> = copies.iter().map(|(s, id)| format!("{}:{}:{}", s.as_str(), service, id)).collect();
        // Reserve all targets together, so starting from a different mirror
        // cannot launch a second walk over an already-running group.
        {
            let mut jobs = self.creator_jobs.lock();
            if keys.iter().any(|k| jobs.contains(k)) {
                return Err(Error::other("This creator is already being refreshed or queued"));
            }
            jobs.extend(keys.iter().cloned());
        }
        let me = self.clone();
        let name = me.local_creator(site, &service, &creator_id).ok().flatten()
            .map_or(creator_id, |c| c.name);
        let key = crate::activity::new_job_key("force-refresh");
        me.emit_job("force-refresh", key.clone(), format!("{name}: force refreshing posts…"), false);
        tauri::async_runtime::spawn(async move {
            let mut refreshed = 0usize;
            let mut failed = 0usize;
            let mut list_failed = 0usize;
            let result = match me.http.network.enter() {
                Ok(mut lease) => lease.run(Box::pin(async {
                    for (n, (s, id)) in copies.iter().enumerate() {
                        let label = format!("{name} · {} ({}/{})", s.label(), n + 1, copies.len());
                        let posts = match me.all_creator_posts(*s, &service, id, Some(0), |count| {
                            me.emit_job("force-refresh", key.clone(), format!("{label}: reading post list ({count})…"), false)
                        }).await {
                            Ok(posts) => posts,
                            Err(e) => {
                                if matches!(e, Error::NetworkPaused) { return Err(e); }
                                log::warn!("Force refreshing {label}: could not list posts: {e}");
                                list_failed += 1;
                                continue;
                            }
                        };
                        let mut seen = HashSet::new();
                        let ids: Vec<_> = posts.into_iter().map(|p| p.id).filter(|id| seen.insert(id.clone())).collect();
                        let total = ids.len();
                        for (i, post_id) in ids.iter().enumerate() {
                            me.emit_job("force-refresh", key.clone(),
                                format!("{label}: refreshing post {}/{total}…", i + 1), false);
                            match Box::pin(me.fetch_post_detail_with_ttl(*s, &service, id, post_id, None)).await {
                                Ok(()) => refreshed += 1,
                                Err(e) => {
                                    if matches!(e, Error::NetworkPaused) { return Err(e); }
                                    failed += 1;
                                    log::warn!("Force refreshing {label}, post {post_id}: {e}");
                                }
                            }
                        }
                    }
                    Ok::<(), Error>(())
                })).await.unwrap_or(Err(Error::NetworkPaused)),
                Err(_) => Err(Error::NetworkPaused),
            };
            {
                let mut jobs = me.creator_jobs.lock();
                for k in keys { jobs.remove(&k); }
            }
            let summary = format!("{name}: {refreshed} post details refreshed, {failed} failed, {list_failed} mirror lists failed");
            me.emit_job("force-refresh", key, match result {
                Ok(()) => summary,
                Err(e) => format!("{summary}; stopped: {e}"),
            }, true);
            let _ = me.app.emit("subscriptions-changed", ());
        });
        Ok(())
    }

    // ---- subscriptions ----------------------------------------------------------

    pub fn subscriptions(&self) -> Result<Vec<Subscription>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare(
            "SELECT s.site, s.service, s.creator_id, COALESCE(c.display_name, c.name, s.name), s.enabled, s.auto_download, s.created_at,
                    s.last_checked, s.last_new_at, s.last_new_count, s.last_error, c.avatar_thumbhash
             FROM subscriptions s
             LEFT JOIN creators c ON c.site = s.site AND c.service = s.service AND c.id = s.creator_id
             ORDER BY s.last_new_at DESC, COALESCE(c.display_name, c.name, s.name) COLLATE NOCASE",
        )?;
        let rows = st.query_map([], |r| {
            let site = SiteId::parse(&r.get::<_, String>(0)?).unwrap_or(SiteId::Kemono);
            let service: String = r.get(1)?;
            let creator_id: String = r.get(2)?;
            let avatar_url = self.creator_images(site, &service, &creator_id).0;
            Ok(Subscription {
                site,
                service,
                creator_id,
                name: r.get(3)?,
                enabled: r.get(4)?,
                auto_download: r.get(5)?,
                created_at: r.get(6)?,
                last_checked: r.get(7)?,
                last_new_at: r.get(8)?,
                last_new_count: r.get(9)?,
                last_error: r.get(10)?,
                avatar_thumbhash: r.get(11)?,
                avatar_url,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn is_subscribed(&self, site: SiteId, service: &str, id: &str) -> Result<bool> {
        self.is_subscribed_on(&self.db.conn()?, site, service, id)
    }

    pub fn is_subscribed_on(
        &self,
        conn: &crate::db::Conn,
        site: SiteId,
        service: &str,
        id: &str,
    ) -> Result<bool> {
        // A follow is of the creator, not of one site's copy: a linked copy
        // that's followed counts.
        Ok(conn
            .prepare_cached(
                "SELECT 1 FROM subscriptions s WHERE s.service = ?2 AND (
                   (s.site = ?1 AND s.creator_id = ?3)
                   OR EXISTS (SELECT 1 FROM creator_links l
                              WHERE l.site = ?1 AND l.service = ?2 AND l.creator_id = ?3
                                AND l.other_site = s.site AND l.other_id = s.creator_id))",
            )?
            .exists(params![site.as_str(), service, id])?)
    }

    /// The creator's copies on the enabled sites that have the service
    /// (this one first, then in the sites' order).
    fn follow_group(&self, site: SiteId, service: &str, creator_id: &str) -> Vec<(SiteId, String)> {
        let settings = self.settings();
        let order = settings.ordered_sites();
        let mut g: Vec<(SiteId, String)> = self
            .creator_group(site, service, creator_id)
            .unwrap_or_else(|_| vec![(site, creator_id.to_string())])
            .into_iter()
            .filter(|(s, _)| {
                *s == site || (settings.site_enabled(*s) && s.services().contains(&service))
            })
            .collect();
        g.sort_by_key(|(s, _)| (*s != site, order.iter().position(|o| o == s)));
        g
    }

    /// Follow the copies of followed creators that were linked since (a
    /// follow is of the creator on every site). New copies start from now:
    /// their existing posts count as handled, and the same post already
    /// downloaded through another site is never fetched twice anyway.
    pub async fn extend_follows(self: &Arc<Self>) -> Result<usize> {
        let subs: Vec<(String, String, String, bool, bool)> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT site, service, creator_id, enabled, auto_download FROM subscriptions",
            )?;
            let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        let mut added = 0;
        for (site, service, id, enabled, auto) in subs {
            let Ok(site) = SiteId::parse(&site) else { continue };
            for (s, cid) in self.follow_group(site, &service, &id).into_iter().skip(1) {
                if self.own_subscription(s, &service, &cid)? || self.is_blacklisted(s, &service, &cid) {
                    continue;
                }
                if self.subscribe_one(s, &service, &cid, false, auto).await.is_ok() {
                    added += 1;
                    if !enabled {
                        self.db.conn()?.execute(
                            "UPDATE subscriptions SET enabled = 0 WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                            params![s.as_str(), service, cid],
                        )?;
                    }
                }
            }
        }
        Ok(added)
    }

    /// This site's copy itself is followed.
    fn own_subscription(&self, site: SiteId, service: &str, id: &str) -> Result<bool> {
        Ok(self
            .db
            .conn()?
            .prepare_cached("SELECT 1 FROM subscriptions WHERE site = ?1 AND service = ?2 AND creator_id = ?3")?
            .exists(params![site.as_str(), service, id])?)
    }

    /// Follow a creator: on this site and every other site linked to it
    /// (and those linked later). `backfill` downloads the existing posts
    /// too; otherwise only posts that appear from now on are downloaded.
    pub async fn subscribe(
        self: &Arc<Self>,
        site: SiteId,
        service: &str,
        creator_id: &str,
        backfill: bool,
        auto_download: bool,
    ) -> Result<()> {
        if self.is_blacklisted(site, service, creator_id) {
            return Err(Error::other(
                "this creator is blacklisted; remove them from the blacklist first",
            ));
        }
        for (s, id) in self.follow_group(site, service, creator_id) {
            if s != site && self.is_blacklisted(s, service, &id) {
                continue;
            }
            self.subscribe_one(s, service, &id, backfill, auto_download).await?;
        }
        // The creator's linked accounts (other platforms) too, when that's
        // on (Settings): each on every site that has it.
        for (osite, osvc, oid) in self.accounts_followed_together(service, creator_id) {
            for (s, id) in self.follow_group(osite, &osvc, &oid) {
                if self.is_blacklisted(s, &osvc, &id) {
                    continue;
                }
                if let Err(e) = self.subscribe_one(s, &osvc, &id, backfill, auto_download).await {
                    log::info!("following linked account {osvc}/{id} on {}: {e}", s.label());
                }
            }
        }
        Ok(())
    }

    async fn subscribe_one(
        self: &Arc<Self>,
        site: SiteId,
        service: &str,
        creator_id: &str,
        backfill: bool,
        auto_download: bool,
    ) -> Result<()> {
        if self.is_blacklisted(site, service, creator_id) {
            return Err(Error::other(
                "this creator is blacklisted; remove them from the blacklist first",
            ));
        }
        let name = self.creator_name(site, service, creator_id).await;
        let db = self.db.clone();
        let (service, creator_id) = (service.to_owned(), creator_id.to_owned());
        let (inserted, service, creator_id, name) =
            tauri::async_runtime::spawn_blocking(move || -> Result<_> {
                let inserted = db.conn()?.execute(
                    "INSERT OR IGNORE INTO subscriptions (site, service, creator_id, name, auto_download, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![site.as_str(), service, creator_id, name, auto_download, now()],
                )?;
                Ok((inserted, service, creator_id, name))
            })
            .await
            .map_err(|e| Error::other(e.to_string()))??;
        if inserted == 0 {
            return Ok(());
        }
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            if !backfill {
                // Baseline: everything that exists now counts as handled.
                let key = format!("baseline:{}:{}:{}", site.as_str(), service, creator_id);
                match me
                    .collect_posts(site, &service, &creator_id, true, |_| {})
                    .await
                {
                    Ok(posts) => {
                        let _ = me.mark_handled(&posts);
                        let _ = me.db.conn().and_then(|c| {
                            c.execute(
                                "UPDATE subscriptions SET last_checked = ?4 WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                                params![site.as_str(), service, creator_id, now()],
                            )
                            .map_err(Into::into)
                        });
                        me.emit_job(
                            "follow",
                            key,
                            format!("Following {name} ({} existing posts skipped)", posts.len()),
                            true,
                        );
                    }
                    Err(e) => me.emit_job(
                        "follow",
                        key,
                        format!("Following {name}, but the first check failed: {e}"),
                        true,
                    ),
                }
            } else {
                let _ = me.sync_subscription_mode(site, &service, &creator_id, true).await;
            }
            let _ = me.app.emit("subscriptions-changed", ());
        });
        Ok(())
    }

    /// Stop following a creator, on every site.
    pub fn unsubscribe(&self, site: SiteId, service: &str, creator_id: &str) -> Result<()> {
        let conn = self.db.conn()?;
        for (s, svc, id) in self.copies_followed(site, service, creator_id) {
            conn.execute(
                "DELETE FROM subscriptions WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                params![s.as_str(), svc, id],
            )?;
        }
        let _ = self.app.emit("subscriptions-changed", ());
        Ok(())
    }

    pub fn update_subscription(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        enabled: Option<bool>,
        auto_download: Option<bool>,
    ) -> Result<()> {
        let conn = self.db.conn()?;
        for (s, svc, id) in self.copies_followed(site, service, creator_id) {
            conn.execute(
                "UPDATE subscriptions SET enabled = COALESCE(?4, enabled), auto_download = COALESCE(?5, auto_download)
                 WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                params![s.as_str(), svc, id, enabled, auto_download],
            )?;
        }
        Ok(())
    }

    /// Every copy of the creator (linked, on any site), for changes to a
    /// follow: they're one follow.
    fn copies_followed(&self, site: SiteId, service: &str, creator_id: &str) -> Vec<(SiteId, String, String)> {
        let mut out: Vec<(SiteId, String, String)> = self
            .creator_group(site, service, creator_id)
            .unwrap_or_else(|_| vec![(site, creator_id.to_string())])
            .into_iter()
            .map(|(s, i)| (s, service.to_string(), i))
            .collect();
        // With the linked accounts, when they're followed together.
        for (osite, osvc, oid) in self.accounts_followed_together(service, creator_id) {
            for (s, i) in self.creator_group(osite, &osvc, &oid).unwrap_or_else(|_| vec![(osite, oid.clone())]) {
                out.push((s, osvc.clone(), i));
            }
        }
        out
    }

    /// Check one followed creator for new posts and queue them.
    /// A followed creator's posts not handled yet, newest first. On sites
    /// whose "updated" time can be trusted, the creator's whole post list is
    /// kept stored (read in full once, then only when "updated" changes, and
    /// only as far as the newest unhandled posts); elsewhere pages are read
    /// until one holds only handled posts.
    async fn new_posts_of(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<Vec<Post>> {
        if !trusts_updated(site) {
            return self
                .collect_posts(site, service, creator_id, true, |_| {})
                .await;
        }
        let updated = self
            .creator(site, service, creator_id)
            .await
            .map(|c| c.updated)
            .unwrap_or(0);
        match self.creator_sync(site, service, creator_id)? {
            Some((synced, _)) if updated > 0 && updated <= synced => Ok(Vec::new()),
            Some(_) => {
                let posts = self
                    .collect_posts(site, service, creator_id, true, |_| {})
                    .await?;
                self.mark_synced(site, service, creator_id, updated, false)?;
                Ok(posts)
            }
            None => {
                // First check since this was added: read the whole list once.
                let all = self
                    .collect_posts(site, service, creator_id, false, |_| {})
                    .await?;
                self.mark_synced(site, service, creator_id, updated, true)?;
                // Same as paging until a page of only handled posts.
                let mut out = Vec::new();
                for page in all.chunks(50) {
                    let mut any = false;
                    for p in page {
                        if !self.is_handled(site, service, creator_id, &p.id)? {
                            out.push(p.clone());
                            any = true;
                        }
                    }
                    if !any {
                        break;
                    }
                }
                Ok(out)
            }
        }
    }

    pub async fn sync_subscription(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<usize> {
        Box::pin(self.sync_subscription_mode(site, service, creator_id, false)).await
    }

    async fn sync_subscription_mode(
        &self, site: SiteId, service: &str, creator_id: &str, backfill: bool,
    ) -> Result<usize> {
        let mut network = self.http.network.enter()?;
        let (name, auto_download): (String, bool) = self.db.conn()?.query_row(
            "SELECT name, auto_download FROM subscriptions WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
            params![site.as_str(), service, creator_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let backfill = backfill && auto_download;
        let backfill_key = backfill.then(|| format!("{}:{}:{}", site.as_str(), service, creator_id));
        if let Some(k) = &backfill_key {
            if !self.creator_jobs.lock().insert(k.clone()) {
                return Ok(0); // An explicit bulk run already covers these posts.
            }
        }
        let key = crate::activity::new_job_key("sync");
        self.emit_job("sync", key.clone(), format!("Checking {name}…"), false);
        // Keep the nested sync and post-detail futures off the IPC stack.
        // Storing them inline can overflow the Windows worker's stack.
        let result = network.run(Box::pin(async {
            if backfill {
                let (posts, files, _) = self.queue_creator_backfill(site, service, creator_id, &name, |message| {
                    self.emit_job("sync", key.clone(), message, false);
                }).await?;
                return Ok((posts, name.clone(), Some(files)));
            }
            let new_posts = self.new_posts_of(site, service, creator_id).await?;
            if auto_download {
                if let Err(e)=Box::pin(self.recheck_followed_previews(site,service,creator_id)).await {
                    log::warn!("checking older preview posts of {creator_id}: {e}");
                }
            }
            let fresh_name = self.creator_name(site, service, creator_id).await;
            if auto_download {
                // Small batches get full post text for post.json; big backfills
                // use the list data to keep request counts polite.
                let fetch_detail = site.downloads_need_detail()
                    || (self.settings().write_metadata && new_posts.len() <= 25);
                for p in &new_posts {
                    let post = if (fetch_detail || is_dm_id(&p.id)) && !p.is_detail {
                        Box::pin(self.post(site, service, creator_id, &p.id))
                            .await
                            .unwrap_or_else(|_| p.clone())
                    } else {
                        p.clone()
                    };
                    self.enqueue_post(&post, &fresh_name, 0)?;
                }
            } else {
                self.mark_handled(&new_posts)?;
            }
            Ok::<_, Error>((new_posts.len(), fresh_name, None))
        })).await.unwrap_or(Err(Error::NetworkPaused));
        if let Some(k) = backfill_key {
            self.creator_jobs.lock().remove(&k);
        }
        if matches!(&result, Err(Error::NetworkPaused)) {
            self.emit_job("sync", key, format!("{name}: network paused"), true);
            return Err(Error::NetworkPaused);
        }
        let stop_on_db_error = |e: &Error| {
            self.emit_job("sync", key.clone(), format!("{name}: {e}"), true);
        };
        let conn = self.db.conn().inspect_err(stop_on_db_error)?;
        match &result {
            Ok((n, fresh_name, backfilled)) => {
                conn.execute(
                    "UPDATE subscriptions SET last_checked = ?4, last_error = NULL, name = ?5,
                       last_new_count = CASE WHEN ?6 > 0 THEN ?6 ELSE last_new_count END,
                       last_new_at = CASE WHEN ?6 > 0 THEN ?4 ELSE last_new_at END
                     WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                    params![
                        site.as_str(),
                        service,
                        creator_id,
                        now(),
                        fresh_name,
                        if backfilled.is_some() { 0 } else { *n as i64 }
                    ],
                ).map_err(Error::from).inspect_err(stop_on_db_error)?;
                let msg = if let Some(files) = backfilled {
                    format!("{name}: queued {files} files from {n} existing posts")
                } else if *n > 0 {
                    format!("{name}: {n} new posts")
                } else {
                    format!("{name}: up to date")
                };
                self.emit_job("sync", key, msg, true);
            }
            Err(e) => {
                conn.execute(
                    "UPDATE subscriptions SET last_checked = ?4, last_error = ?5
                     WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                    params![site.as_str(), service, creator_id, now(), e.to_string()],
                ).map_err(Error::from).inspect_err(stop_on_db_error)?;
                self.emit_job("sync", key, format!("{name}: {e}"), true);
            }
        }
        let _ = self.app.emit("subscriptions-changed", ());
        result.map(|(n, _, _)| n)
    }

    /// Subscriptions whose last check is older than the sync interval.
    pub fn due_subscriptions(&self, force: bool) -> Result<Vec<(SiteId, String, String)>> {
        let interval = self.settings().check_interval_hours as i64 * 3600;
        let cutoff = if force { i64::MAX } else { now() - interval };
        let conn = self.db.conn()?;
        let mut st = conn.prepare(
            "SELECT site, service, creator_id FROM subscriptions WHERE enabled = 1 AND last_checked <= ?1 ORDER BY last_checked",
        )?;
        let rows = st.query_map([cutoff], |r| {
            Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (site, service, id) = row?;
            if let Ok(site) = SiteId::parse(&site) {
                // Switched-off sites aren't checked.
                if self.settings().site_enabled(site) {
                    out.push((site, service, id));
                }
            }
        }
        Ok(out)
    }

    // ---- accounts -----------------------------------------------------------------

    pub fn restore_sessions(&self) -> Result<()> {
        let hosts = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare("SELECT host, session FROM host_accounts")?;
            let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (host, legacy) in hosts {
            let session = if host_uses_api_key(&host) {
                match crate::credential_vault::get(&self.db, "file-host-key", &host, Some(&legacy)) {
                    Ok(key) => key,
                    Err(_) => {
                        log::warn!("Could not restore a file-host API key from the system credential store");
                        None
                    }
                }
            } else {
                Some(legacy)
            };
            self.http.set_host_session(&host, session);
        }
        let conn = self.db.conn()?;
        let mut st = conn.prepare("SELECT site, cookies FROM accounts")?;
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (site, cookies) = row?;
            if let Ok(site) = SiteId::parse(&site) {
                self.http.set_cookies(site, Some(cookies));
            }
        }
        Ok(())
    }

    pub fn accounts(&self) -> Result<Vec<AccountInfo>> {
        let conn = self.db.conn()?;
        let mut out = Vec::new();
        for site in SiteId::ALL {
            let row: Option<(String, i64)> = conn
                .query_row(
                    "SELECT username, logged_in_at FROM accounts WHERE site = ?1",
                    [site.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            out.push(AccountInfo {
                site,
                username: row.as_ref().map(|r| r.0.clone()),
                logged_in_at: row.map(|r| r.1),
            });
        }
        Ok(out)
    }

    pub async fn login(&self, site: SiteId, username: &str, password: &str) -> Result<()> {
        let cookies = match site.family() {
            Family::Kemono => kemono::login(&self.http, site, username, password).await?,
            Family::OnlyHaven => onlyhaven::login(&self.http, site, username, password).await?,
        };
        // Validate the candidate without replacing the working session.
        if site.family() == Family::OnlyHaven
            && !onlyhaven::logged_in(&self.http, site, Some(&cookies)).await?
        {
            return Err(Error::other("logged in, but the site doesn't recognise the session"));
        }
        self.db.conn()?.execute(
            "INSERT INTO accounts (site, username, cookies, logged_in_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(site) DO UPDATE SET username = excluded.username, cookies = excluded.cookies,
               logged_in_at = excluded.logged_in_at",
            params![site.as_str(), username, cookies, now()],
        )?;
        self.http.set_cookies(site, Some(cookies));
        Ok(())
    }

    // ---- file host accounts (MEGA, ...) --------------------------------------------

    pub async fn host_accounts(&self, only: Option<&str>) -> Result<Vec<HostAccountInfo>> {
        use crate::external::{GOFILE, MEGA, PIXELDRAIN};
        let mut out = Vec::new();
        for (host, label, api_key) in [(MEGA, "MEGA", false), (PIXELDRAIN, "Pixeldrain", true), (GOFILE, "Gofile", true)] {
            if only.is_some_and(|only| only != host) {
                continue;
            }
            let row: Option<(String, i64)> = self
                .db
                .conn()?
                .query_row(
                    "SELECT username, logged_in_at FROM host_accounts WHERE host = ?1",
                    [host],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let mut info = HostAccountInfo {
                host: host.into(),
                label: label.into(),
                api_key,
                username: None,
                logged_in_at: None,
                quota: None,
                quota_error: None,
            };
            if let (Some((user, at)), Some(session)) = (row, self.http.host_session(host)) {
                info.username = Some(user);
                info.logged_in_at = Some(at);
                if host == GOFILE {
                    out.push(info);
                    continue;
                }
                let quota = if host == MEGA {
                    crate::external::mega_quota(&self.http, &session).await
                } else {
                    crate::external::pixeldrain_quota(&self.http, &session).await
                };
                match quota {
                    Ok(q) => info.quota = Some(q),
                    Err(e) => info.quota_error = Some(e.to_string()),
                }
            }
            out.push(info);
        }
        Ok(out)
    }

    pub async fn host_login(
        &self,
        host: &str,
        username: &str,
        password: &str,
        code: Option<&str>,
    ) -> Result<()> {
        let session = match host {
            crate::external::MEGA => {
                crate::external::mega_login(&self.http, username, password, code).await?
            }
            crate::external::PIXELDRAIN | crate::external::GOFILE => password.trim().to_string(),
            h => return Err(Error::other(format!("no login for {h}"))),
        };
        let username = match host {
            crate::external::PIXELDRAIN => {
                crate::external::pixeldrain_login(&self.http, &session).await?
            }
            crate::external::GOFILE => crate::external::gofile_login(&self.http, &session).await?,
            _ => username.trim().to_string(),
        };
        let api_key = host_uses_api_key(host);
        if api_key {
            crate::credential_vault::set(&self.db, "file-host-key", host, Some(&session))?;
        }
        self.db.conn()?.execute(
            "INSERT INTO host_accounts (host, username, session, logged_in_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(host) DO UPDATE SET username = excluded.username,
               session = CASE WHEN ?5 THEN host_accounts.session ELSE excluded.session END,
               logged_in_at = excluded.logged_in_at",
            params![host, username, if api_key { "" } else { &session }, now(), api_key],
        )?;
        self.http.set_host_session(host, Some(session));
        self.clear_gofile_listings(host)?;
        Ok(())
    }

    pub async fn host_logout(&self, host: &str) -> Result<()> {
        if let Some(sid) = self.http.host_session(host) {
            if host == crate::external::MEGA {
                crate::external::mega_logout(&self.http, &sid).await;
            }
        }
        if host_uses_api_key(host) {
            crate::credential_vault::set(&self.db, "file-host-key", host, None)?;
        } else {
            self.db.conn()?.execute("DELETE FROM host_accounts WHERE host = ?1", [host])?;
        }
        self.http.set_host_session(host, None);
        self.clear_gofile_listings(host)?;
        Ok(())
    }

    fn clear_gofile_listings(&self, host: &str) -> Result<()> {
        if host == crate::external::GOFILE {
            self.db.conn()?.execute(
                "DELETE FROM external_links WHERE link LIKE 'https://gofile.io/d/%'",
                [],
            )?;
        }
        Ok(())
    }

    pub fn logout(&self, site: SiteId) -> Result<()> {
        self.db
            .conn()?
            .execute("DELETE FROM accounts WHERE site = ?1", [site.as_str()])?;
        self.http.set_cookies(site, None);
        Ok(())
    }

    pub async fn favorite_creators(&self, site: SiteId) -> Result<Vec<Creator>> {
        if !self.http.has_session(site) {
            return Err(Error::Unauthorized(site.label().into()));
        }
        let favs = match site.family() {
            Family::Kemono => kemono::favorite_creators(&self.http, site).await?,
            Family::OnlyHaven => onlyhaven::bookmarked_creators(&self.http, site).await?,
        };
        self.upsert_creators(&favs)?;
        Ok(favs)
    }

    pub async fn favorite_posts(&self, site: SiteId) -> Result<Vec<Post>> {
        if !self.http.has_session(site) {
            return Err(Error::Unauthorized(site.label().into()));
        }
        let posts = match site.family() {
            Family::Kemono => kemono::favorite_posts(&self.http, site).await?,
            Family::OnlyHaven => onlyhaven::bookmarked_posts(&self.http, site).await?,
        };
        self.store_posts(&posts)?;
        Ok(posts)
    }

    /// Re-read one site's favorites into the local list, then apply the
    /// auto-follow / auto-download settings. Returns (creators, posts).
    pub async fn refresh_favorites(self: &Arc<Self>, site: SiteId) -> Result<(usize, usize)> {
        let key = format!("favorites:{}", site.as_str());
        self.emit_job(
            "favorites",
            key.clone(),
            format!("Reading {} favorites…", site.label()),
            false,
        );
        let result = async {
            let creators = self.favorite_creators(site).await?;
            let posts = self.favorite_posts(site).await?;
            {
                let mut conn = self.db.conn()?;
                let tx = conn.write_transaction()?;
                // When each was first seen, kept across refreshes.
                let seen: HashMap<(String, String, String, String), i64> = {
                    let mut st = tx.prepare(
                        "SELECT kind, service, creator_id, post_id, COALESCE(first_seen, fetched_at)
                         FROM site_favorites WHERE site = ?1",
                    )?;
                    let rows = st.query_map([site.as_str()], |r| {
                        Ok(((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?), r.get(4)?))
                    })?;
                    rows.collect::<std::result::Result<_, _>>()?
                };
                let first_seen = |kind: &str, service: &str, creator_id: &str, post_id: &str| {
                    seen.get(&(kind.into(), service.into(), creator_id.into(), post_id.into()))
                        .copied()
                        .unwrap_or_else(now)
                };
                tx.execute("DELETE FROM site_favorites WHERE site = ?1", [site.as_str()])?;
                {
                    let mut st = tx.prepare(
                        "INSERT OR REPLACE INTO site_favorites (site, kind, service, creator_id, post_id, position, data, fetched_at, first_seen)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    )?;
                    for (i, c) in creators.iter().enumerate() {
                        st.execute(params![site.as_str(), "creator", c.service, c.id, "", i as i64, serde_json::to_string(c)?, now(), first_seen("creator", &c.service, &c.id, "")])?;
                    }
                    for (i, p) in posts.iter().enumerate() {
                        st.execute(params![site.as_str(), "post", p.service, p.creator_id, p.id, i as i64, serde_json::to_string(p)?, now(), first_seen("post", &p.service, &p.creator_id, &p.id)])?;
                    }
                }
                tx.commit()?;
            }
            for p in &posts {
                self.log_unsupported_links(p);
            }
            self.db.set_setting(&format!("favorites.{}.at", site.as_str()), &now().to_string())?;
            self.db.set_setting(&format!("favorites.{}.error", site.as_str()), "")?;
            Ok::<(usize, usize), Error>((creators.len(), posts.len()))
        }
        .await;
        match &result {
            Ok((c, p)) => {
                self.emit_job(
                    "favorites",
                    key,
                    format!(
                        "{}: {c} favorite creators, {p} favorite posts",
                        site.label()
                    ),
                    true,
                );
                self.apply_favorite_automation(site).await;
            }
            Err(e) => {
                let _ = self.db.set_setting(
                    &format!("favorites.{}.error", site.as_str()),
                    &e.to_string(),
                );
                self.emit_job(
                    "favorites",
                    key,
                    format!("{} favorites: {e}", site.label()),
                    true,
                );
            }
        }
        let _ = self.app.emit("favorites-changed", ());
        result
    }

    /// Auto-follow favorite creators / auto-download favorite posts, if on.
    async fn apply_favorite_automation(self: &Arc<Self>, site: SiteId) {
        let s = self.settings();
        if s.auto_follow_favorites {
            if let Ok(list) = self.favorite_creator_list(Some(site), false) {
                for f in list {
                    let c = &f.creator;
                    let _ = self
                        .subscribe(site, &c.service, &c.id, s.auto_follow_backfill, true)
                        .await;
                }
            }
        }
        if s.auto_download_favorite_posts {
            let _ = self.download_favorite_posts(Some(site)).await;
        }
    }

    /// Sites whose favorites are due for a refresh (logged in, older than the interval).
    pub fn favorites_due(&self) -> Vec<SiteId> {
        let hours = self.settings().favorites_refresh_hours as i64;
        SiteId::ALL
            .into_iter()
            .filter(|s| self.settings().site_enabled(*s) && self.http.has_session(*s))
            .filter(|s| {
                let at: i64 = self
                    .db
                    .get_setting(&format!("favorites.{}.at", s.as_str()))
                    .ok()
                    .flatten()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                now() - at >= hours * 3600
            })
            .collect()
    }

    pub fn favorites_status(&self) -> Result<Vec<FavoritesStatus>> {
        let conn = self.db.conn()?;
        let mut out = Vec::new();
        for site in self.settings().ordered_sites() {
            let count = |kind: &str| -> Result<i64> {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM site_favorites WHERE site = ?1 AND kind = ?2",
                    params![site.as_str(), kind],
                    |r| r.get(0),
                )?)
            };
            let get = |k: &str| {
                self.db
                    .get_setting(&format!("favorites.{}.{k}", site.as_str()))
                    .ok()
                    .flatten()
            };
            out.push(FavoritesStatus {
                site,
                logged_in: self.http.has_session(site),
                refreshed_at: get("at").and_then(|v| v.parse().ok()).unwrap_or(0),
                creators: count("creator")?,
                posts: count("post")?,
                error: get("error").filter(|e| !e.is_empty()),
            });
        }
        Ok(out)
    }

    /// Favorited creators from all sites. Followed and blacklisted ones are
    /// left out unless `include_followed`.
    /// Of the same creator on several sites, the copy the sites updated
    /// most recently (for the newest picture and name).
    pub fn freshest_copy(
        &self,
        conn: &crate::db::Conn,
        service: &str,
        members: &[(SiteId, String)],
    ) -> Result<Option<Creator>> {
        let mut best: Option<Creator> = None;
        for (s, cid) in members {
            if let Some(c) = self.local_creator_on(conn, *s, service, cid)? {
                if best.as_ref().is_none_or(|b| c.updated > b.updated) {
                    best = Some(c);
                }
            }
        }
        Ok(best)
    }

    pub fn favorite_creator_list(
        &self,
        site: Option<SiteId>,
        include_followed: bool,
    ) -> Result<Vec<FavoriteCreator>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare(
            "SELECT site, data, COALESCE(first_seen, fetched_at), position FROM site_favorites
             WHERE kind = 'creator' AND (?1 IS NULL OR site = ?1) ORDER BY site, position",
        )?;
        let rows = st.query_map([site.map(|s| s.as_str())], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (site_s, data, favorited_at, position) = row?;
            let Ok(site) = SiteId::parse(&site_s) else {
                continue;
            };
            if !self.settings().site_enabled(site) {
                continue;
            }
            let Ok(mut c) = serde_json::from_str::<Creator>(&data) else {
                continue;
            };
            if self.is_blacklisted(site, &c.service, &c.id) {
                continue;
            }
            let followed = self.is_subscribed_on(&conn, site, &c.service, &c.id)?;
            if followed && !include_followed {
                continue;
            }
            // Fresher name/images from the creator store when available.
            if let Some(local) = self.local_creator_on(&conn, site, &c.service, &c.id)? {
                c = local;
            }
            out.push(FavoriteCreator {
                creator: c,
                followed,
                favorited_at,
                position,
                sites: Vec::new(),
            });
        }
        Ok(out)
    }

    /// Favorite creators from all sites, one entry per creator: favorites
    /// that are the same creator (matched by the platform's own ID in
    /// `creator_links`) join the first one's entry. A creator followed on
    /// any of their sites counts as followed.
    pub fn merged_favorite_creators(&self, include_followed: bool) -> Result<Vec<FavoriteCreator>> {
        let favs = self.favorite_creator_list(None, true)?;
        let favs_by_key: Vec<((SiteId, String, String), i64)> = favs
            .iter()
            .map(|f| {
                (
                    (
                        f.creator.site,
                        f.creator.service.clone(),
                        f.creator.id.clone(),
                    ),
                    f.favorited_at,
                )
            })
            .collect();
        let favorited: HashSet<(SiteId, String, String)> = favs
            .iter()
            .map(|f| {
                (
                    f.creator.site,
                    f.creator.service.clone(),
                    f.creator.id.clone(),
                )
            })
            .collect();
        let conn = self.db.conn()?;
        let mut links = conn.prepare_cached(
            "SELECT other_site, other_id FROM creator_links
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND other_id IS NOT NULL",
        )?;
        let settings = self.settings();
        let mut grouped: HashSet<(SiteId, String, String)> = HashSet::new();
        let mut out = Vec::new();
        for mut f in favs {
            let service = f.creator.service.clone();
            if grouped.contains(&(f.creator.site, service.clone(), f.creator.id.clone())) {
                continue;
            }
            let mut sites = Vec::new();
            let mut todo = vec![(f.creator.site, f.creator.id.clone())];
            while let Some((s, cid)) = todo.pop() {
                if !grouped.insert((s, service.clone(), cid.clone())) {
                    continue;
                }
                let next: Vec<(String, String)> = links
                    .query_map(params![s.as_str(), service, cid], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?
                    .filter_map(|r| r.ok())
                    .collect();
                for (o, oid) in next {
                    if let Ok(o) = SiteId::parse(&o) {
                        if settings.site_enabled(o) {
                            todo.push((o, oid));
                        }
                    }
                }
                sites.push(CreatorSite {
                    site: s,
                    followed: self.is_subscribed_on(&conn, s, &service, &cid)?,
                    favorited: favorited.contains(&(s, service.clone(), cid.clone())),
                    creator_id: cid,
                });
            }
            f.followed = sites.iter().any(|m| m.followed);
            if f.followed && !include_followed {
                continue;
            }
            let members: Vec<(SiteId, String)> = sites
                .iter()
                .map(|m| (m.site, m.creator_id.clone()))
                .collect();
            if let Some(fresh) = self.freshest_copy(&conn, &service, &members)? {
                f.creator.avatar_url = fresh.avatar_url;
                f.creator.avatar_thumbhash = fresh.avatar_thumbhash;
                f.creator.updated = f.creator.updated.max(fresh.updated);
            }
            for other in &favs_by_key {
                if sites
                    .iter()
                    .any(|m| m.site == other.0 .0 && m.creator_id == other.0 .2)
                    && other.0 .1 == service
                {
                    f.favorited_at = f.favorited_at.min(other.1);
                }
            }
            f.sites = sites;
            out.push(f);
        }
        Ok(out)
    }

    /// Favorited posts from all sites, with their download state.
    pub fn favorite_post_list(&self, site: Option<SiteId>) -> Result<Vec<LibraryPost>> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare(
            "SELECT site, data FROM site_favorites WHERE kind = 'post' AND (?1 IS NULL OR site = ?1) ORDER BY site, position",
        )?;
        let rows = st.query_map([site.map(|s| s.as_str())], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (site_s, data) = row?;
            let Ok(site) = SiteId::parse(&site_s) else {
                continue;
            };
            if !self.settings().site_enabled(site) {
                continue;
            }
            let Ok(mut post) = serde_json::from_str::<Post>(&data) else {
                continue;
            };
            if self.is_blacklisted(site, &post.service, &post.creator_id) {
                continue;
            }
            if post.creator_name.is_none() {
                post.creator_name = self
                    .local_creator_on(&conn, site, &post.service, &post.creator_id)?
                    .map(|c| c.display_name.unwrap_or(c.name));
            }
            let state = self
                .post_download_states_on(
                    &conn,
                    site,
                    &post.service,
                    &post.creator_id,
                    std::slice::from_ref(&post.id),
                )?
                .into_iter()
                .next();
            out.push(LibraryPost {
                post,
                state,
                last_download: 0,
                bytes: 0,
                booru: None,
            });
        }
        Ok(out)
    }

    /// Follow every favorited creator not followed yet. Returns how many.
    pub async fn follow_all_favorites(self: &Arc<Self>, backfill: bool) -> Result<usize> {
        // One follow per creator: their other sites are used for load
        // sharing and as a fallback anyway.
        let list = self.merged_favorite_creators(false)?;
        let mut n = 0;
        for f in &list {
            let c = &f.creator;
            if self
                .subscribe(c.site, &c.service, &c.id, backfill, true)
                .await
                .is_ok()
            {
                n += 1;
            }
        }
        let _ = self.app.emit("favorites-changed", ());
        Ok(n)
    }

    /// Queue every favorited post that isn't fully downloaded. Returns files queued.
    pub async fn download_favorite_posts(self: &Arc<Self>, site: Option<SiteId>) -> Result<usize> {
        let mut files = 0;
        for lp in self.favorite_post_list(site)? {
            let p = &lp.post;
            if lp.state.as_ref().is_some_and(|s| s.state == "complete") {
                continue;
            }
            if let Ok(n) = self
                .download_post(p.site, &p.service, &p.creator_id, &p.id)
                .await
            {
                files += n;
            }
        }
        Ok(files)
    }

    /// Follow every creator in one site's favorites (Accounts page).
    pub async fn import_favorites(self: &Arc<Self>, site: SiteId, backfill: bool) -> Result<usize> {
        self.refresh_favorites(site).await?;
        let mut added = 0;
        for f in self.favorite_creator_list(Some(site), false)? {
            let c = &f.creator;
            if self
                .subscribe(site, &c.service, &c.id, backfill, true)
                .await
                .is_ok()
            {
                added += 1;
            }
        }
        Ok(added)
    }

    pub async fn set_site_favorite(
        &self,
        site: SiteId,
        service: &str,
        id: &str,
        fav: bool,
    ) -> Result<()> {
        match site.family() {
            Family::Kemono => kemono::set_favorite(&self.http, site, service, id, fav).await,
            Family::OnlyHaven => Err(Error::other("not supported on this site")),
        }
    }
}

/// Whether a library file is on disk, looked at now: `Some(true)` it is
/// (with the expected size, when known), `Some(false)` it's gone or another
/// size, `None` the drive couldn't say (busy or unreachable), which never
/// counts as gone.
pub fn probe_library_file(dest: &str, size: Option<i64>) -> Option<bool> {
    match std::fs::metadata(dest) {
        // An archive deleted after extracting: its folder stands in for it.
        Ok(m) if m.is_dir() => Some(true),
        Ok(m) if m.is_file() => Some(match size {
            Some(sz) if sz > 0 => m.len() as i64 == sz,
            _ => m.len() > 0,
        }),
        Ok(_) => Some(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

#[cfg(test)]
mod favorites_tests {
    use std::sync::Arc;

    use r2d2_sqlite::rusqlite::params;

    use super::Core;
    use crate::db::{now, Db};
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::{Creator, SiteId};

    #[test]
    fn creator_sync_keeps_the_ipc_future_small() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.path().join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Core::new(app.handle().clone(), db, http, Settings::default(), crate::storage::Dirs::for_test(tmp.path()));
        let future = core.sync_subscription(SiteId::Kemono, "patreon", "example");
        assert!(std::mem::size_of_val(&future) <= 2048);
    }

    fn creator(id: &str) -> Creator {
        Creator {
            site: SiteId::Pawchive,
            service: "patreon".into(),
            id: id.into(),
            name: format!("Creator {id}"),
            display_name: None,
            avatar_url: None,
            banner_url: None,
            avatar_thumbhash: None,
            indexed: 0,
            updated: 0,
            favorited: 0,
            post_count: None,
        }
    }

    fn post(id: &str, title: &str, published: i64) -> crate::sites::Post {
        crate::sites::Post {
            site: SiteId::Pawchive,
            service: "patreon".into(),
            creator_id: "12116330".into(),
            creator_name: None,
            id: id.into(),
            title: title.into(),
            text: String::new(),
            html: None,
            published,
            added: 0,
            edited: None,
            files: vec![],
            tags: vec![],
            is_detail: false,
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
        }
    }

    #[test]
    fn bulk_extraction_tracks_each_new_standalone_archive_only() {
        let temp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&temp.path().join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let settings = Settings {
            download_root: temp.path().join("downloads").to_string_lossy().into_owned(),
            share_download_load: false,
            ..Settings::default()
        };
        let core = Core::new(app.handle().clone(), db.clone(), http, settings, crate::storage::Dirs::for_test(temp.path()));
        let mut p = post("archive-bulk-test", "Archives", 1);
        let file = |name: &str, preview: bool| -> crate::sites::MediaFile {
            serde_json::from_value(serde_json::json!({
                "url": format!("https://example.invalid/{name}"), "name": name,
                "kind": if name.ends_with(".png") { "image" } else { "archive" }, "previewOnly": preview,
            })).unwrap()
        };
        p.files = vec![file("old.zip", false)];
        assert_eq!(core.enqueue_post(&p, "Fixture", 10).unwrap(), 1);
        db.conn().unwrap().execute("UPDATE downloads SET status = 'failed' WHERE name = 'old.zip'", []).unwrap();
        p.files.extend([
            file("one.zip", false), file("two.7z", false), file("still.png", false),
            file("split.part1.rar", false), file("only-preview.zip", true),
        ]);
        core.enqueue_post_mode(&p, "Fixture", 10, None, false, true).unwrap();
        let conn = db.conn().unwrap();
        let mut q = conn.prepare(
            "SELECT name, status, archive_download_requests.download_id IS NOT NULL
             FROM downloads LEFT JOIN archive_download_requests ON downloads.id = archive_download_requests.download_id
             ORDER BY name"
        ).unwrap();
        let rows: Vec<(String, String, bool)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(rows.iter().filter(|r| r.2).map(|r| r.0.as_str()).collect::<Vec<_>>(), ["one.zip", "two.7z"]);
        for name in ["old.zip", "still.png", "split.part1.rar"] {
            assert!(rows.iter().any(|r| r.0 == name && r.1 == "queued" && !r.2), "{rows:?}");
        }
    }

    #[test]
    fn mismatch_library_query_uses_only_one_connection() {
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        {
            let app = tauri::test::mock_app();
            let db = Db::open(&tmp.join("t.db")).unwrap();
            let http = Arc::new(Http::new(db.clone()).unwrap());
            let core = Core::new(app.handle().clone(), db.clone(), http, Settings::default(), crate::storage::Dirs::for_test(&tmp));
            db.conn().unwrap().execute_batch(
                "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, sha256, md5, completed_at)
                 VALUES ('kemono','booru','test','booru-xbooru-1','u1','fixture1','1.webm','sha1','actual',1),
                        ('kemono','booru','test','booru-xbooru-2','u2','fixture2','2.webm','sha2','matching',2),
                        ('kemono','booru','test','booru-xbooru-3','u3','fixture3','3.webm','sha3','actual',3);
                 INSERT INTO booru_posts (booru, post_id, url, tags, fetched_at, md5, sha256)
                 VALUES ('xbooru','1','u1','[]',1,'advertised','sha1'), ('xbooru','2','u2','[]',1,'matching','sha2');
                 INSERT INTO hydrus_sync (client_id, library_id, state, error, updated_at)
                 VALUES ('test', 1, 'retry', 'example note', 1);"
            ).unwrap();
            // Leave one of the 32 database connections available. Even the
            // per-file Hydrus note lookup must reuse the listing connection.
            let held = (0..31).map(|_| db.conn().unwrap()).collect::<Vec<_>>();
            for term in ["booru_md5_mismatch", crate::boorus::HASH_MISMATCH_TAG] {
                let q = super::LibraryQuery { q: term.into(), boorus: "only".into(), ..Default::default() };
                let p = core.library_search(&q, 0, 60).unwrap();
                assert_eq!(p.total, Some(1));
                assert_eq!(p.items[0].post.id, "booru-xbooru-1");
                assert!(p.items[0].post.tags.iter().any(|t| t == crate::boorus::HASH_MISMATCH_TAG));
            }
            drop(held);
        }
    }

    #[test]
    fn saved_booru_placeholder_uses_its_existing_media_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.path().join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Core::new(app.handle().clone(), db.clone(), http, Settings::default(), crate::storage::Dirs::for_test(tmp.path()));
        db.conn().unwrap().execute(
            "INSERT INTO library_files (id, site, service, creator_id, post_id, url, dest, name, sha256, md5, completed_at)
             VALUES (1, 'kemono', 'booru', 'test', 'booru-rule34us-912', 'https://example.invalid/post', 'already-saved.mp4', '912.bin', 'fixture-sha', 'fixture-md5', 1)",
            [],
        ).unwrap();
        let q = super::LibraryQuery { boorus: "only".into(), kinds: vec!["video".into()], ..Default::default() };
        let p = core.library_search(&q, 0, 10).unwrap();
        assert_eq!(p.total, Some(1));
        assert_eq!(p.items[0].booru.as_ref().unwrap().name.as_deref(), Some("912.mp4"));
        let lib = core.library_file_details(1).unwrap().unwrap().library.unwrap();
        assert_eq!(lib.name, "912.mp4");
        assert_eq!(lib.dest, "already-saved.mp4");
        let stored: String = db.conn().unwrap().query_row("SELECT name FROM library_files WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(stored, "912.bin"); // Old rows work without a migration or file access.
    }

    #[test]
    fn downloaded_booru_file_types_filter_before_pagination() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.path().join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Core::new(app.handle().clone(), db.clone(), http, Settings::default(), crate::storage::Dirs::for_test(tmp.path()));
        db.conn().unwrap().execute_batch(
            "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, sha256, md5, completed_at)
             VALUES ('kemono','booru','test','booru-xbooru-1','u1','fixture1','1.webm','sha1','md51',1),
                    ('kemono','booru','test','booru-xbooru-2','u2','fixture2','2.GIF','sha2','md52',2),
                    ('kemono','booru','test','booru-xbooru-3','u3','fixture3','3.jpg','sha3','md53',3),
                    ('kemono','booru','test','booru-xbooru-4','u4','fixture4','4.mp4','sha4','md54',4);
             INSERT INTO booru_posts (booru, post_id, url, tags, fetched_at, md5, sha256)
             VALUES ('xbooru','1','u1','[]',1,'md51','sha1'), ('xbooru','2','u2','[]',1,'md52','sha2'),
                    ('xbooru','3','u3','[]',1,'md53','sha3'), ('xbooru','4','u4','[]',1,'md54','sha4');"
        ).unwrap();
        let mut q = super::LibraryQuery { site: Some("booru:xbooru".into()), boorus: "only".into(), ..Default::default() };
        assert_eq!(core.library_search(&q, 0, 1).unwrap().total, Some(4));
        for (kind, id) in [("image", "booru-xbooru-3"), ("gif", "booru-xbooru-2")] {
            q.kinds = vec![kind.into()];
            let page = core.library_search(&q, 0, 1).unwrap();
            assert_eq!(page.total, Some(1));
            assert_eq!(page.items[0].post.id, id);
        }
        q.site = None;
        q.kinds = vec!["video".into()];
        let first = core.library_search(&q, 0, 1).unwrap();
        assert_eq!(first.total, Some(2));
        assert!(first.has_more);
        assert_eq!(first.items[0].post.id, "booru-xbooru-4");
        let next = core.library_search(&q, first.next_offset, 1).unwrap();
        assert_eq!(next.items[0].post.id, "booru-xbooru-1");
        assert!(!next.has_more);
    }

    #[test]
    fn preview_only_posts_are_flagged_copied_and_lifted() {
        use crate::sites::{MediaFile, MediaKind, PreviewOnly};
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Core::new(app.handle().clone(), db.clone(), http, Settings::default(), crate::storage::Dirs::for_test(&tmp));
        let file = |sha: &str| MediaFile {
            url: format!("https://x/{sha}.jpg"),
            preview_only: false,
            alternates: vec![],
            name: "a.jpg".into(),
            kind: MediaKind::Image,
            thumb_url: None,
            thumbhash: None,
            sha256: Some(sha.into()),
            md5: None,
            uploaded: None,
            size: None,
            width: None,
            height: None,
            duration_ms: None,
        };
        // Kemono's copy is stored first, then Pawchive says it has only previews.
        let mut kemono = post("33827989", "t", 1);
        kemono.site = SiteId::Kemono;
        kemono.files = vec![file("aa11")];
        core.store_posts(std::slice::from_ref(&kemono)).unwrap();
        let mut paw = post("33827989", "t", 1);
        paw.files = vec![file("aa11"), file("bb22")];
        paw.is_detail = true;
        paw.preview = Some(PreviewOnly { state: Some("pending".into()), same_as: None, since: 0 });
        core.store_posts(std::slice::from_ref(&paw)).unwrap();
        let (svc, cid) = ("patreon", "12116330");
        assert_eq!(core.preview_of(SiteId::Pawchive, svc, cid, "33827989").unwrap().state.as_deref(), Some("pending"));
        assert_eq!(core.preview_of(SiteId::Kemono, svc, cid, "33827989").unwrap().same_as, Some(SiteId::Pawchive));
        // cum.st's copy, stored later with the same file, is flagged too;
        // one with other files isn't.
        let mut cumst = post("33827989", "t", 1);
        cumst.site = SiteId::Cumst;
        cumst.files = vec![file("bb22")];
        core.store_posts(std::slice::from_ref(&cumst)).unwrap();
        assert!(core.preview_of(SiteId::Cumst, svc, cid, "33827989").is_some());
        // A list with changed files is not authoritative; the detailed
        // response confirms the mixed copy and lifts the global flag.
        cumst.files = vec![file("bb22"), file("cc33")];
        core.store_posts(std::slice::from_ref(&cumst)).unwrap();
        assert!(core.preview_of(SiteId::Cumst, svc, cid, "33827989").is_some());
        let mut mixed = cumst.clone();
        core.classify_preview_copy(&mut mixed).unwrap();
        assert!(mixed.preview.is_none());
        assert!(mixed.files[0].preview_only);
        assert!(!mixed.files[1].preview_only);
        cumst.is_detail = true;
        // Include an original archive rather than a second preview image.
        cumst.files[0].preview_only = true;
        cumst.files[1].name = "original.jpg".into();
        let mut zip = file("dd55");
        zip.name = "original.zip".into();
        zip.kind = MediaKind::Archive;
        cumst.files.push(zip);
        core.store_posts(std::slice::from_ref(&cumst)).unwrap();
        assert!(core.preview_of(SiteId::Cumst, svc, cid, "33827989").is_none());
        core.classify_preview_copy(&mut cumst).unwrap();
        assert!(cumst.preview.is_none());
        assert_eq!(cumst.files.iter().map(|f| f.preview_only).collect::<Vec<_>>(), vec![true,false,false]);
        // A different site's broad preview declaration may be stale. Respect
        // the mixed copy's explicit per-file metadata.
        paw.files = vec![file("aa11"), file("bb22"), file("cc33"), file("dd55")];
        core.store_posts(std::slice::from_ref(&paw)).unwrap();
        core.classify_preview_copy(&mut cumst).unwrap();
        assert!(cumst.preview.is_none());
        assert!(!cumst.files[1].preview_only && !cumst.files[2].preview_only);
        assert!(core.preview_of(SiteId::Cumst, svc, cid, "33827989").is_none());
        // Do not overwrite another site's own declaration when matching hashes.
        kemono.preview = Some(PreviewOnly { state: Some("its-own".into()), same_as: None, since: 0 });
        core.store_posts(std::slice::from_ref(&kemono)).unwrap();
        core.store_posts(std::slice::from_ref(&paw)).unwrap();
        assert_eq!(core.preview_of(SiteId::Kemono, svc, cid, "33827989").unwrap().state.as_deref(), Some("its-own"));
        // Pawchive's full post without the flag lifts its own.
        paw.preview = None;
        paw.files = vec![file("dd44")];
        core.store_posts(std::slice::from_ref(&paw)).unwrap();
        assert!(core.preview_of(SiteId::Pawchive, svc, cid, "33827989").is_none());
        assert_eq!(core.preview_posts(10).unwrap().len(), 3);
    }

    #[test]
    fn followed_preview_unlock_queues_only_missing_originals() {
        use crate::sites::{MediaFile, MediaKind, PreviewOnly};
        let temp=tempfile::tempdir().unwrap();
        let root=temp.path();
        let app=tauri::test::mock_app();
        let db=Db::open(&root.join("t.db")).unwrap();
        let core=Core::new(app.handle().clone(),db.clone(),Arc::new(Http::new(db.clone()).unwrap()),
            Settings { download_root:root.join("downloads").to_string_lossy().into_owned(),
                write_metadata:false, write_link_files:false, share_download_load:false, ..Settings::default() },
            crate::storage::Dirs::for_test(root));
        let file=|name:&str,hash:char| MediaFile {
            url:format!("https://example.invalid/{name}"),name:name.into(),kind:MediaKind::Image,
            sha256:Some(hash.to_string().repeat(64)),preview_only:false,alternates:vec![],
            thumb_url:None,thumbhash:None,md5:None,uploaded:None,size:Some(123),width:None,height:None,duration_ms:None,
        };
        let preview=|id:&str| {
            let mut p=post(id,"Preview fixture",1);
            p.is_detail=true;
            p.preview=Some(PreviewOnly{state:Some("pending".into()),same_as:None,since:0});
            p
        };
        let conn=db.conn().unwrap();
        conn.execute("INSERT INTO subscriptions(site,service,creator_id,name,created_at) VALUES('pawchive','patreon','12116330','Fixture',0)",[]).unwrap();
        let mut p=preview("unlock");
        core.store_posts(std::slice::from_ref(&p)).unwrap();
        core.mark_handled(std::slice::from_ref(&p)).unwrap();
        let mut list=p.clone();
        list.is_detail=false; list.preview=None; list.files=vec![file("new.png",'a')];
        core.store_posts(std::slice::from_ref(&list)).unwrap();
        assert!(core.preview_of(p.site,&p.service,&p.creator_id,&p.id).is_some());
        p.preview=None;
        core.store_posts(std::slice::from_ref(&p)).unwrap(); // empty detail: still pending
        assert!(core.preview_of(p.site,&p.service,&p.creator_id,&p.id).is_some());
        p.files=vec![file("new.png",'a'),file("paused.png",'b'),file("blocked.png",'c')];
        conn.execute("INSERT INTO downloads(site,service,creator_id,creator_name,post_id,url,dest,name,sha256,status,created_at,updated_at)
            VALUES('pawchive','patreon','12116330','Fixture','unlock',?1,?2,'paused.png',?3,'paused',0,0)",
            params![p.files[1].url,root.join("paused.png").to_string_lossy(),p.files[1].sha256]).unwrap();
        conn.execute("INSERT INTO blocked_files(sha256,name,source,added_at) VALUES(?1,'blocked.png','you',0)",
            params![p.files[2].sha256]).unwrap();
        core.store_posts(std::slice::from_ref(&p)).unwrap();
        assert!(core.preview_of(p.site,&p.service,&p.creator_id,&p.id).is_none());
        assert_eq!(conn.query_row("SELECT download_pending FROM preview_posts WHERE post_id='unlock'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
        assert_eq!(core.queue_preview_upgrade(&p).unwrap(),1);
        assert_eq!(core.queue_preview_upgrade(&p).unwrap(),0);
        assert_eq!(conn.query_row("SELECT status FROM downloads WHERE post_id='unlock' AND name='new.png'",[],|r|r.get::<_,String>(0)).unwrap(),"queued");
        assert_eq!(conn.query_row("SELECT status FROM downloads WHERE post_id='unlock' AND name='paused.png'",[],|r|r.get::<_,String>(0)).unwrap(),"paused");
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM downloads WHERE post_id='unlock' AND name='blocked.png'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        assert_eq!(conn.query_row("SELECT download_pending FROM preview_posts WHERE post_id='unlock'",[],|r|r.get::<_,i64>(0)).unwrap(),0);

        // A paused follow keeps its pending upgrade without starting it.
        conn.execute("UPDATE subscriptions SET enabled=0",[]).unwrap();
        let mut paused=preview("paused-follow");
        core.store_posts(std::slice::from_ref(&paused)).unwrap();
        paused.preview=None; paused.files=vec![file("later.png",'d')];
        core.store_posts(std::slice::from_ref(&paused)).unwrap();
        assert_eq!(core.queue_preview_upgrade(&paused).unwrap(),0);
        conn.execute("UPDATE subscriptions SET enabled=1",[]).unwrap();
        assert_eq!(core.queue_preview_upgrade(&paused).unwrap(),1);

        // A notifications-only follow does not queue originals retroactively.
        conn.execute("UPDATE subscriptions SET auto_download=0",[]).unwrap();
        let mut manual=preview("manual-follow");
        core.store_posts(std::slice::from_ref(&manual)).unwrap();
        manual.preview=None; manual.files=vec![file("manual.png",'e')];
        core.store_posts(std::slice::from_ref(&manual)).unwrap();
        conn.execute("UPDATE subscriptions SET auto_download=1",[]).unwrap();
        assert_eq!(core.queue_preview_upgrade(&manual).unwrap(),0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn force_refresh_reads_cached_details_on_selected_and_merged_mirrors() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let temp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&temp.path().join("test.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
        let requests = seen.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0; 4096];
                let n = socket.read(&mut buf).await.unwrap();
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request.split_whitespace().nth(1).unwrap().to_owned();
                requests.lock().push(path.clone());
                // Keep the job active long enough to exercise its overlap guard.
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                let body = if path.contains("/user/paw/") {
                    if path.ends_with("/profile") {
                        serde_json::json!({"id":"paw","name":"Fixture","service":"patreon","updated":500})
                    } else if path.contains("/posts?") {
                        serde_json::json!([{"id":"10","user":"paw","service":"patreon","title":"list","published":500}])
                    } else {
                        serde_json::json!({"post":{"id":"10","user":"paw","service":"patreon","title":"fresh paw","published":500}})
                    }
                } else if path.contains("/user/cum/") {
                    if path.contains("/posts?") {
                        serde_json::json!({"posts":[{"id":"10","creatorId":"cum","service":"patreon","title":"list"}]})
                    } else if path.contains("/dms?") {
                        serde_json::json!({"dms":[]})
                    } else {
                        serde_json::json!({"id":"10","creatorId":"cum","service":"patreon","title":"fresh cum"})
                    }
                } else {
                    panic!("unexpected request: {path}")
                }.to_string();
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            }
        });
        let mut settings = Settings::default();
        for site in [SiteId::Pawchive, SiteId::Cumst] {
            settings.base_urls.insert(site.as_str().into(), base.clone());
            settings.site_limits.insert(site.as_str().into(), crate::settings::SiteLimits { max_files: 1, file_gap_ms: 50, api_gap_ms: 50 });
        }
        settings.disabled_sites.retain(|s| s != "pawchive" && s != "cumst");
        http.apply_settings(&settings);
        let core = Arc::new(Core::new(app.handle().clone(), db.clone(), http, settings, crate::storage::Dirs::for_test(temp.path())));
        db.conn().unwrap().execute("INSERT INTO creator_links (site,service,creator_id,other_site,other_id,checked_at) VALUES
            ('pawchive','patreon','paw','cumst','cum',0),('cumst','patreon','cum','pawchive','paw',0)", []).unwrap();
        for (site, id, body) in [
            (SiteId::Pawchive, "paw", r#"{"post":{"id":"10","user":"paw","service":"patreon","title":"stale"}}"#),
            (SiteId::Cumst, "cum", r#"{"id":"10","creatorId":"cum","service":"patreon","title":"stale"}"#),
        ] {
            let mut p = post("10", "stale", 500);
            p.site = site;
            p.creator_id = id.into();
            p.is_detail = true;
            core.store_posts(std::slice::from_ref(&p)).unwrap();
            core.mark_handled(std::slice::from_ref(&p)).unwrap();
            core.mark_synced(site, "patreon", id, 500, true).unwrap();
            db.cache_put(&format!("{}|0|{base}/api/v1/patreon/user/{id}/post/10", site.as_str()), body.as_bytes()).unwrap();
        }
        // A single-site action must not read its linked mirror.
        let wait = || async {
            tokio::time::timeout(std::time::Duration::from_secs(20), async {
                while !core.creator_jobs.lock().is_empty() {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }).await.unwrap();
        };
        core.force_refresh_creator_posts(SiteId::Pawchive, "patreon".into(), "paw".into(), false).unwrap();
        assert!(core.force_refresh_creator_posts(SiteId::Pawchive, "patreon".into(), "paw".into(), false).is_err());
        wait().await;
        assert_eq!(core.cached_post(SiteId::Pawchive, "patreon", "paw", "10").unwrap().unwrap().title, "fresh paw");
        assert_eq!(core.cached_post(SiteId::Cumst, "patreon", "cum", "10").unwrap().unwrap().title, "stale");
        assert!(!seen.lock().iter().any(|p| p.contains("/user/cum/")));

        // A merged action reserves both copies, even when started from the other mirror.
        core.force_refresh_creator_posts(SiteId::Pawchive, "patreon".into(), "paw".into(), true).unwrap();
        assert!(core.force_refresh_creator_posts(SiteId::Cumst, "patreon".into(), "cum".into(), false).is_err());
        wait().await;
        assert_eq!(core.cached_post(SiteId::Cumst, "patreon", "cum", "10").unwrap().unwrap().title, "fresh cum");
        assert_eq!(seen.lock().iter().filter(|p| p.ends_with("/user/paw/post/10")).count(), 2);
        assert_eq!(seen.lock().iter().filter(|p| p.ends_with("/user/cum/post/10")).count(), 1);
        let before = seen.lock().len();
        // Ordinary detail navigation now sees the new cached response, not the stale one.
        assert_eq!(crate::sites::kemono::post(&core.http, SiteId::Pawchive, "patreon", "paw", "10").await.unwrap().title, "fresh paw");
        assert_eq!(crate::sites::onlyhaven::post(&core.http, SiteId::Cumst, "patreon", "cum", "10").await.unwrap().title, "fresh cum");
        assert_eq!(seen.lock().len(), before);
        assert_eq!(db.conn().unwrap().query_row("SELECT COUNT(*) FROM downloads", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        // An explicit pause prevents admission, with no leaked reservation.
        core.http.network.set_paused(true);
        assert!(matches!(core.force_refresh_creator_posts(SiteId::Pawchive, "patreon".into(), "paw".into(), true), Err(crate::error::Error::NetworkPaused)));
        assert!(core.creator_jobs.lock().is_empty());
        server.abort();
    }

    #[test]
    fn cached_library_count_does_not_hide_new_hosted_attachments() {
        use crate::sites::{MediaFile, MediaKind};
        let temp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&temp.path().join("test.db")).unwrap();
        let core = Core::new(app.handle().clone(), db.clone(), Arc::new(Http::new(db.clone()).unwrap()),
            Settings::default(), crate::storage::Dirs::for_test(temp.path()));
        let mut p = post("10", "fixture", 500);
        p.is_detail = true;
        let file = |name: &str, sha: &str| MediaFile {
            url: format!("https://example.invalid/{name}"), name: name.into(), kind: MediaKind::Image,
            sha256: Some(sha.repeat(64)), size: Some(4), preview_only: false, alternates: vec![],
            thumb_url: None, thumbhash: None, md5: None, uploaded: None, width: None, height: None, duration_ms: None,
        };
        p.files = vec![file("saved.png", "a")];
        core.store_posts(std::slice::from_ref(&p)).unwrap();
        let dest = temp.path().join("saved.png");
        std::fs::write(&dest, b"keep").unwrap();
        let conn = db.conn().unwrap();
        conn.execute("INSERT INTO library_posts (site,service,creator_id,post_id,file_count,updated_at)
            VALUES (?1,?2,?3,?4,1,0)", params![p.site.as_str(),p.service,p.creator_id,p.id]).unwrap();
        conn.execute("INSERT INTO library_files (site,service,creator_id,post_id,url,dest,name,sha256,size,completed_at)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,4,0)", params![p.site.as_str(),p.service,p.creator_id,p.id,p.files[0].url,dest.to_string_lossy(),p.files[0].name,p.files[0].sha256]).unwrap();
        drop(conn);
        assert!(core.library_says_complete(p.site,&p.service,&p.creator_id,&p.id).unwrap());
        p.files.push(file("new.png","b"));
        core.store_posts(std::slice::from_ref(&p)).unwrap();
        assert!(!core.library_says_complete(p.site,&p.service,&p.creator_id,&p.id).unwrap());
        db.conn().unwrap().execute("INSERT INTO blocked_files (sha256,name,source,added_at) VALUES (?1,'new.png','you',0)", [&p.files[1].sha256]).unwrap();
        assert!(core.library_says_complete(p.site,&p.service,&p.creator_id,&p.id).unwrap());
    }

    #[test]
    fn post_cache_prune_keeps_downloaded_posts() {
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Core::new(app.handle().clone(), db.clone(), http, Settings::default(), crate::storage::Dirs::for_test(&tmp));
        let (site, svc, cid) = (SiteId::Pawchive, "patreon", "12116330");
        let mut posts: Vec<_> = (0..40).map(|i| post(&format!("{}", 1000 + i), "t", 1000 + i)).collect();
        for p in &mut posts {
            p.text = "x".repeat(60_000);
        }
        core.store_posts(&posts).unwrap();
        core.mark_synced(site, svc, cid, 500, true).unwrap();
        let conn = db.conn().unwrap();
        // Oldest first, but the first post is downloaded.
        for (i, p) in posts.iter().enumerate() {
            conn.execute("UPDATE posts SET fetched_at = ?1 WHERE id = ?2", params![i as i64, p.id]).unwrap();
        }
        conn.execute(
            "INSERT INTO library_posts (site, service, creator_id, post_id, file_count, updated_at) VALUES (?1, ?2, ?3, '1000', 1, 0)",
            params![site.as_str(), svc, cid],
        )
        .unwrap();
        conn.execute("INSERT INTO downloads(site,service,creator_id,creator_name,post_id,url,dest,name,status,created_at,updated_at)
                      VALUES (?1,?2,?3,'fixture','1001','queued-url','queued-file','queued-file','queued',0,0)",
                     params![site.as_str(),svc,cid]).unwrap();
        drop(conn);
        let (before, kept) = core.post_cache_bytes().unwrap();
        assert!(before > 2 * 1024 * 1024 && kept > 0 && kept < before);
        let (after, removed) = core.prune_post_cache(1).unwrap();
        assert!(after <= 1024 * 1024 && removed > 0);
        assert!(core.cached_post(site, svc, cid, "1000").unwrap().is_some());
        assert!(core.cached_post(site, svc, cid, "1001").unwrap().is_some());
        assert!(core.cached_post(site, svc, cid, "1002").unwrap().is_none());
        assert!(core.cached_post(site, svc, cid, "1039").unwrap().is_some());
        // The stored list isn't whole any more: read it in full again.
        assert!(core.creator_sync(site, svc, cid).unwrap().is_none());
    }

    #[test]
    fn stored_post_list_is_used_while_updated_is_unchanged() {
        use crate::sites::PostQuery;
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Core::new(
            app.handle().clone(),
            db.clone(),
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        );
        let (site, svc, cid) = (SiteId::Pawchive, "patreon", "12116330");
        let posts: Vec<_> = (0..130)
            .map(|i| post(&format!("{}", 1000 + i), "t", 1000 + i))
            .collect();
        core.store_posts(&posts).unwrap();
        let q = PostQuery::default();
        // Never read in full: nothing to trust.
        assert!(core
            .stored_posts_page(site, svc, cid, &q, 500)
            .unwrap()
            .is_none());
        core.mark_synced(site, svc, cid, 500, true).unwrap();
        let page = core
            .stored_posts_page(site, svc, cid, &q, 500)
            .unwrap()
            .unwrap();
        assert_eq!(
            (page.items.len(), page.total, page.has_more),
            (100, Some(130), true)
        );
        assert_eq!(page.items[0].id, "1129");
        let rest = core
            .stored_posts_page(
                site,
                svc,
                cid,
                &PostQuery {
                    offset: page.next_offset,
                    ..Default::default()
                },
                500,
            )
            .unwrap()
            .unwrap();
        assert_eq!((rest.items.len(), rest.has_more), (30, false));
        // The creator changed since: read the site again.
        assert!(core
            .stored_posts_page(site, svc, cid, &q, 501)
            .unwrap()
            .is_none());
        // Searches and tags go to the site.
        let search = PostQuery {
            q: Some("x".into()),
            ..Default::default()
        };
        assert!(core
            .stored_posts_page(site, svc, cid, &search, 500)
            .unwrap()
            .is_none());
        // An incremental read keeps the full-read time.
        let (_, full_at) = core.creator_sync(site, svc, cid).unwrap().unwrap();
        core.mark_synced(site, svc, cid, 501, false).unwrap();
        assert_eq!(
            core.creator_sync(site, svc, cid).unwrap(),
            Some((501, full_at))
        );
        drop(core);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn explicit_refollow_backfills_even_when_handled_and_unchanged() {
        use crate::sites::{MediaFile, MediaKind};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let temp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let db = Db::open(&temp.path().join("test.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let (site, service, creator_id) = (SiteId::Pawchive, "patreon", "12116330");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        // Only the unchecked follow may ask for the list. Checked follow
        // must use the complete local index when the watermark hasn't moved.
        let listener = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            let len = socket.read(&mut request).await.unwrap();
            assert!(String::from_utf8_lossy(&request[..len]).contains("/posts?o=0"));
            let body = br#"[{"id":"10","user":"12116330","service":"patreon","title":"fixture","published":500}]"#;
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await.unwrap();
            socket.write_all(body).await.unwrap();
        });
        let mut settings = Settings {
            download_root: temp.path().join("dl").to_string_lossy().into_owned(),
            write_metadata: false,
            write_link_files: false,
            ..Default::default()
        };
        settings.base_urls.insert(site.as_str().into(), base.clone());
        http.apply_settings(&settings);
        let core = Arc::new(Core::new(app.handle().clone(), db.clone(), http, settings, crate::storage::Dirs::for_test(temp.path())));
        let mut who = creator(creator_id);
        who.updated = 500;
        core.upsert_creators(&[who]).unwrap();
        let profile_key = format!("{}|0|{base}/api/v1/{service}/user/{creator_id}/profile", site.as_str());
        db.cache_put(&profile_key, br#"{"id":"12116330","service":"patreon","updated":500}"#).unwrap();

        let count = || db.conn().unwrap().query_row("SELECT COUNT(*) FROM downloads", [], |r| r.get::<_, i64>(0)).unwrap();
        let check_completed = || async {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let checked: i64 = db.conn().unwrap().query_row(
                        "SELECT last_checked FROM subscriptions WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                        params![site.as_str(), service, creator_id], |r| r.get(0),
                    ).unwrap();
                    if checked > 0 { break; }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }).await.expect("follow job should finish");
        };

        core.subscribe_one(site, service, creator_id, false, true).await.unwrap();
        check_completed().await;
        listener.await.unwrap();
        assert_eq!(count(), 0);
        assert!(core.is_handled(site, service, creator_id, "10").unwrap());
        core.unsubscribe(site, service, creator_id).unwrap();

        let mut fixture = post("10", "fixture", 500);
        fixture.is_detail = true;
        for (name, sha) in [("saved.png", "a".repeat(64)), ("missing.png", "b".repeat(64))] {
            fixture.files.push(MediaFile {
                url: format!("https://assets.invalid/{name}"),
                name: name.into(), kind: MediaKind::Image,
                sha256: Some(sha), size: Some(4),
                preview_only: false, alternates: vec![],
                thumb_url: None, thumbhash: None, md5: None,
                uploaded: None, width: None, height: None, duration_ms: None,
            });
        }
        core.store_posts(std::slice::from_ref(&fixture)).unwrap();
        let dest = temp.path().join("saved.png");
        std::fs::write(&dest, b"keep").unwrap();
        let saved = &fixture.files[0];
        db.conn().unwrap().execute(
            "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, sha256, size, completed_at)
             VALUES (?1, ?2, ?3, '10', ?4, ?5, ?6, ?7, 4, 0)",
            params![site.as_str(), service, creator_id, saved.url, dest.to_string_lossy(), saved.name, saved.sha256],
        ).unwrap();
        core.mark_synced(site, service, creator_id, 500, true).unwrap();
        let watermark = core.creator_sync(site, service, creator_id).unwrap();
        assert!(core.new_posts_of(site, service, creator_id).await.unwrap().is_empty());

        core.subscribe_one(site, service, creator_id, true, true).await.unwrap();
        check_completed().await;
        assert_eq!(count(), 1);
        let url: String = db.conn().unwrap().query_row(
            "SELECT url FROM downloads WHERE post_id = '10' AND status = 'queued'", [], |r| r.get(0),
        ).unwrap();
        assert_eq!(url, fixture.files[1].url);
        assert_eq!(std::fs::read(dest).unwrap(), b"keep");
        assert_eq!(core.creator_sync(site, service, creator_id).unwrap(), watermark);
        assert!(core.is_handled(site, service, creator_id, "10").unwrap());
    }

    #[test]
    fn posts_without_a_publish_date_sort_by_their_best_date() {
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db.clone(),
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        ));
        let newer = post("1", "Published", 1_700_000_000);
        // Only the mirror's date: it stands in for the missing one.
        let mut mirror_only = post("2", "Mirror only", 0);
        mirror_only.added = 1_710_000_000;
        assert_eq!(mirror_only.best_date(), 1_710_000_000);
        let none = post("3", "No date", 0);
        core.store_posts(&[newer.clone(), mirror_only.clone(), none])
            .unwrap();
        let order = |core: &Core| -> Vec<(String, i64)> {
            let conn = core.db.conn().unwrap();
            let mut st = conn
                .prepare("SELECT id, published FROM posts ORDER BY published DESC")
                .unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        let want = vec![
            ("2".to_string(), 1_710_000_000),
            ("1".to_string(), 1_700_000_000),
            ("3".to_string(), 0),
        ];
        assert_eq!(order(&core), want);
        // A later listing without any date keeps the one stored.
        let mut bare = mirror_only;
        bare.added = 0;
        let gen = |core: &Core| -> i64 {
            core.db.conn().unwrap().query_row("SELECT gen FROM posts_gen", [], |r| r.get(0)).unwrap()
        };
        let g = gen(&core);
        core.store_posts(&[bare]).unwrap();
        assert_eq!(order(&core), want);
        // Nothing the stats read changed: the creator's posts_gen stays.
        assert_eq!(gen(&core), g);
        let mut retitled = newer.clone();
        retitled.title = "Renamed".into();
        core.store_posts(&[retitled]).unwrap();
        assert_eq!(gen(&core), g);
        // A new date (or files, or a new post) counts as a change.
        let mut redated = newer.clone();
        redated.published = 1_700_000_500;
        core.store_posts(&[redated]).unwrap();
        assert_eq!(gen(&core), g + 1);
        drop(core);
    }

    #[test]
    fn a_twin_with_a_copy_under_the_same_link_text_is_not_lost() {
        use crate::sites::{MediaFile, MediaKind};
        let file = |url: &str, name: &str| MediaFile {
            kind: MediaKind::Video,
            url: url.into(),
            preview_only: false,
            alternates: vec![],
            name: name.into(),
            thumb_url: None,
            thumbhash: None,
            sha256: None,
            md5: None,
            uploaded: None,
            size: None,
            width: None,
            height: None,
            duration_ms: None,
        };
        let mega = "https://mega.nz/file/xedSyKrL#k";
        let rg = "https://www.redgifs.com/watch/pointlessyouthfulhorseshoecrab";
        let mut p = post("91231964", "D.Va", 0);
        p.html = Some(format!(r#"<a href="{rg}">(White)</a> <a href="{mega}">(White)</a>"#));
        p.files = vec![file(mega, "Dva (White).mp4"), file(rg, "PointlessYouthfulHorseshoecrab.mp4")];
        // MEGA's white failed, RedGifs' "(White)" is still there.
        assert!(!super::twin_lost(&p, mega, &[mega.to_string()]));
        // Both failed: lost.
        assert!(super::twin_lost(&p, mega, &[mega.to_string(), rg.to_string()]));
    }

    #[test]
    fn blocked_files_and_posts_are_skipped() {
        use crate::sites::{MediaFile, MediaKind};
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into_owned(),
            ..Default::default()
        };
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db.clone(),
            http,
            settings,
            crate::storage::Dirs::for_test(&tmp),
        ));
        let h1 = "a".repeat(64);
        let h2 = "b".repeat(64);
        let file = |h: &str, name: &str| MediaFile {
            kind: MediaKind::Image,
            url: format!("https://kemono.cr/data/{}/{}/{h}.png", &h[..2], &h[2..4]),
            preview_only: false,
            alternates: vec![],
            name: name.into(),
            thumb_url: None,
            thumbhash: None,
            sha256: None,
            md5: None,
            uploaded: None,
            size: None,
            width: None,
            height: None,
            duration_ms: None,
        };
        let mut p = post("1", "One", 0);
        p.files = vec![file(&h1, "a.png"), file(&h2, "b.png")];
        // The same file in another post (another creator even).
        let mut q = post("2", "Two", 0);
        q.creator_id = "other".into();
        q.files = vec![file(&h1, "same.png")];
        assert!(core.skip_list(&p).is_empty());

        let f = &p.files[0];
        core.block_file(p.site, &p.service, &p.creator_id, &p.id, &f.url, &f.name, None)
            .unwrap();
        let reasons = |x: &crate::sites::Post| -> Vec<(String, String)> {
            core.skip_list(x).into_iter().map(|s| (s.url, s.reason)).collect()
        };
        // In its post it's "deleted by you" (URL); anywhere else blocked by hash.
        assert_eq!(reasons(&p), vec![(f.url.clone(), "deleted by you".into())]);
        assert_eq!(reasons(&q), vec![(q.files[0].url.clone(), crate::blocks::BLOCKED_FILE.into())]);
        assert_eq!(core.blocks().unwrap().files.len(), 1);
        core.unblock_file(&h1).unwrap();
        assert!(core.skip_list(&p).is_empty() && core.skip_list(&q).is_empty());

        // A whole post, on every site (same platform post ID).
        core.block_post(p.site, &p.service, &p.creator_id, &p.id, "One").unwrap();
        let mut other_site = p.clone();
        other_site.site = SiteId::Coomer;
        assert_eq!(core.skip_list(&other_site).len(), 2);
        assert!(core.skip_list(&q).is_empty());
        assert_eq!(core.blocks().unwrap().posts.len(), 1);
        core.unblock_post(&p.service, &p.id).unwrap();
        assert!(core.skip_list(&p).is_empty());

        // Deleted in Hydrus (setting): blocked by hash.
        assert_eq!(core.block_hashes(&[h2.clone()], "hydrus:Main").unwrap(), 1);
        assert_eq!(reasons(&p), vec![(p.files[1].url.clone(), crate::blocks::BLOCKED_FILE.into())]);
        assert!(core.hash_blocked(&h2.to_uppercase()));
    }

    #[test]
    fn selected_mega_child_does_not_queue_siblings_or_handle_the_post() {
        use crate::external::{ExtFile, Host};

        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into_owned(),
            download_external_links: true,
            ..Default::default()
        };
        let core = Core::new(app.handle().clone(), db.clone(), http, settings, crate::storage::Dirs::for_test(&tmp));
        let link = "https://mega.nz/folder/ROOT#fixture-key";
        let mut p = post("selection", "Fixture", 0);
        p.text = link.into();
        p.html = None;
        p.creator_name = Some("Fixture Creator".into());
        p.files.clear();
        core.store_posts(std::slice::from_ref(&p)).unwrap();
        let files: Vec<ExtFile> = ["a", "b", "c"].iter().map(|id| ExtFile {
            url: format!("{link}/file/{id}"),
            name: format!("{id}.png"),
            size: Some(100),
            host: Host::Mega,
            sha256: None,
            md5: None,
            uploaded: None,
        }).collect();
        db.conn().unwrap().execute(
            "INSERT INTO external_links (link, files, fetched_at) VALUES (?1, ?2, ?3)",
            params![link, serde_json::to_string(&files).unwrap(), now()],
        ).unwrap();

        let select = |urls: Vec<String>| core.download_post_selection(p.site, &p.service, &p.creator_id, &p.id, false, urls);
        let second = files[1].url.clone();
        let third = files[2].url.clone();
        assert_eq!(select(vec![second.clone(), second.clone(), format!("{link}/file/unknown")]).unwrap(), 1);
        assert_eq!(select(vec![second.clone()]).unwrap(), 0);
        assert_eq!(select(vec![third.clone()]).unwrap(), 1);
        let conn = db.conn().unwrap();
        let queued: Vec<String> = conn.prepare("SELECT url FROM downloads ORDER BY id").unwrap()
            .query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(queued, [second, third]);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM handled_posts", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn redgifs_copies_are_skipped_until_the_other_copy_fails() {
        use crate::sites::{MediaFile, MediaKind};
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into_owned(),
            ..Default::default()
        };
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db.clone(),
            http,
            settings,
            crate::storage::Dirs::for_test(&tmp),
        ));
        let file = |url: &str, name: &str| MediaFile {
            kind: MediaKind::Video,
            url: url.into(),
            preview_only: false,
            alternates: vec![],
            name: name.into(),
            thumb_url: None,
            thumbhash: None,
            sha256: None,
            md5: None,
            uploaded: None,
            size: Some(1000),
            width: None,
            height: None,
            duration_ms: None,
        };
        let rg = "https://www.redgifs.com/watch/wideoverduemammoth";
        let mega = "https://mega.nz/file/abc#key";
        let mut p = post("87975080", "Sombra [Animation]", 0);
        p.files = vec![
            file(rg, "WideOverdueMammoth.mp4"),
            file(mega, "Sombra (White).mp4"),
        ];
        let urls = |_: &Core| -> Vec<String> {
            db.conn()
                .unwrap()
                .prepare("SELECT url FROM downloads ORDER BY id")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(|u| u.unwrap())
                .collect()
        };

        // Off (the default): both are downloaded.
        assert!(core.skip_list(&p).is_empty());

        let prefs = super::CreatorPrefs {
            skip_preview_gifs: false,
            skip_redgifs_copies: true,
        };
        core.set_creator_prefs(SiteId::Pawchive, "patreon", "12116330", &prefs)
            .unwrap();
        let skipped = core.skip_list(&p);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].url, rg);
        assert_eq!(skipped[0].reason, super::REDGIFS_COPY);
        core.enqueue_post(&p, "aphy3d", 0).unwrap();
        assert_eq!(urls(&core), vec![mega.to_string()]);

        // A RedGifs-only post keeps its video.
        let mut only = post("1", "RedGifs only", 0);
        only.files = vec![file(rg, "WideOverdueMammoth.mp4")];
        assert!(core.skip_list(&only).is_empty());

        // The exact same file URL can exist in other posts or mirror sites.
        // The current completed copy, not those failures, decides fallback.
        let mark_completed_with_other_failures = |url: &str| {
            let conn = db.conn().unwrap();
            conn.execute("UPDATE downloads SET status = 'done' WHERE url = ?1", params![url]).unwrap();
            for (site, same_post, suffix) in [
                ("cumst", true, "-other-site"),
                ("pawchive", false, "-other-post"),
            ] {
                conn.execute(
                    "INSERT INTO downloads (site, service, creator_id, creator_name, post_id,
                     url, dest, name, status, created_at, updated_at)
                     SELECT ?2, service, creator_id, creator_name,
                       CASE WHEN ?3 THEN post_id ELSE 'different-post' END,
                       url, dest || ?4, name, 'failed', created_at, updated_at
                     FROM downloads WHERE url = ?1 AND status = 'done'",
                    params![url, site, same_post, suffix],
                ).unwrap();
            }
        };
        let remove_other_failures = |url: &str| {
            db.conn().unwrap().execute(
                "DELETE FROM downloads WHERE url = ?1 AND status = 'failed'", params![url],
            ).unwrap();
        };
        mark_completed_with_other_failures(mega);
        assert_eq!(core.redgifs_copies(&p), [rg.to_string()]);
        remove_other_failures(mega);

        // The MEGA copy fails for good: the RedGifs copy is queued instead.
        db.conn()
            .unwrap()
            .execute(
                "UPDATE downloads SET status = 'failed' WHERE url = ?1",
                params![mega],
            )
            .unwrap();
        let n = core
            .queue_redgifs_backup("pawchive", "patreon", "12116330", "87975080")
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(urls(&core), vec![mega.to_string(), rg.to_string()]);
        assert!(core.skip_list(&p).is_empty());

        // Preview GIFs: skipped next to a video, queued as a lower-quality
        // stand-in when that video fails for good.
        let vid = "https://n1.kemono.su/data/aa/scene.mp4";
        let gif = "https://n1.kemono.su/data/bb/scene.gif";
        let mut g = post("555", "Scene", 0);
        g.files = vec![file(vid, "Scene.mp4"), file(gif, "Scene.gif")];
        let prefs = super::CreatorPrefs { skip_preview_gifs: true, skip_redgifs_copies: true };
        core.set_creator_prefs(SiteId::Pawchive, "patreon", "12116330", &prefs).unwrap();
        let skipped = core.skip_list(&g);
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].reason.starts_with(super::PREVIEW_GIF));
        core.enqueue_post(&g, "aphy3d", 0).unwrap();
        assert!(!urls(&core).contains(&gif.to_string()));
        mark_completed_with_other_failures(vid);
        assert!(core.failed_videos(&g).is_empty());
        assert_eq!(core.queue_gif_backup("pawchive", "patreon", "12116330", "555", vid).unwrap(), 0);
        remove_other_failures(vid);
        db.conn()
            .unwrap()
            .execute("UPDATE downloads SET status = 'failed' WHERE url = ?1", params![vid])
            .unwrap();
        let n = core.queue_gif_backup("pawchive", "patreon", "12116330", "555", vid).unwrap();
        assert_eq!(n, 1);
        let (q, orig): (Option<String>, Option<String>) = db
            .conn()
            .unwrap()
            .query_row("SELECT quality, original_url FROM downloads WHERE url = ?1", params![gif], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((q.as_deref(), orig.as_deref()), (Some(super::GIF_STAND_IN), Some(vid)));

        // File rules: a keep line wins over the preview-GIF skip; a skip line
        // with a twin only applies next to the other version.
        let mut h = post("556", "Two races", 0);
        h.files = vec![
            file("https://x/1", "Pinup.mp4"),
            file("https://x/2", "Pinup.gif"),
            file("https://x/3", "Elf_Dark.png"),
            file("https://x/4", "Elf.png"),
            file("https://x/5", "Solo_Dark.png"),
        ];
        let rule = |keep: bool, text: &str, twin: bool| crate::filters::FileRule {
            keep,
            text: text.into(),
            regex: false,
            twin,
            merge: true,
            pair: false,
        };
        core.set_creator_filter(
            SiteId::Pawchive,
            "patreon",
            "12116330",
            &[rule(true, "pinup", false), rule(false, "dark", true)],
        )
        .unwrap();
        let skipped: Vec<String> = core.skip_list(&h).into_iter().map(|x| x.url).collect();
        assert_eq!(skipped, vec!["https://x/3".to_string()]);
        let pairs = core.file_rules_of(&h).pairs;
        assert_eq!(pairs.len(), 1);
        assert_eq!((pairs[0].url.as_str(), pairs[0].twin.as_str(), pairs[0].word.as_str()), ("https://x/3", "https://x/4", "Dark"));

        // The kept version fails for good: its skipped twin downloads
        // instead, as a stand-in labelled with its word.
        core.enqueue_post(&h, "aphy3d", 0).unwrap();
        db.conn()
            .unwrap()
            .execute("UPDATE downloads SET status = 'failed' WHERE url = 'https://x/4'", [])
            .unwrap();
        assert!(core.skip_list(&h).is_empty());
        assert_eq!(core.queue_twin_backup("pawchive", "patreon", "12116330", "556", "https://x/4").unwrap(), 1);
        let q: Option<String> = db
            .conn()
            .unwrap()
            .query_row("SELECT quality FROM downloads WHERE url = 'https://x/3'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(q.as_deref(), Some("Dark"));

        // A pair line: both versions download, and they're known as a pair.
        let pair = crate::filters::FileRule { pair: true, ..rule(false, "dark", true) };
        core.set_creator_filter(SiteId::Pawchive, "patreon", "12116330", &[pair]).unwrap();
        let mut k = post("557", "Pair", 0);
        k.files = vec![file("https://y/1", "Elf_Dark.png"), file("https://y/2", "Elf.png")];
        assert!(core.skip_list(&k).is_empty());
        let pairs = core.file_rules_of(&k).pairs;
        assert_eq!(pairs.len(), 1);
        assert!(!pairs[0].skipped);
    }

    #[test]
    fn stored_post_search_by_title_id_date_and_folder_name() {
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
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
        // 2024-05-08 08:38:33 UTC and 2026-04-02.
        core.store_posts(&[
            post(
                "103853607",
                "For the patch! April 2024 Rewards",
                1_715_157_513,
            ),
            post(
                "174000000",
                "For the patch! APRIL 2026 Rewards",
                1_775_131_200,
            ),
        ])
        .unwrap();
        let ids = |term: &str| -> Vec<String> {
            core.search_stored_posts(SiteId::Pawchive, None, term, 0)
                .unwrap()
                .items
                .into_iter()
                .map(|p| p.id)
                .collect()
        };
        assert_eq!(ids("april 2024 rewards"), vec!["103853607"]);
        assert_eq!(ids("For the patch!").len(), 2);
        assert_eq!(ids("103853607"), vec!["103853607"]);
        assert_eq!(ids("2024-05-08"), vec!["103853607"]);
        assert_eq!(ids("2024-05"), vec!["103853607"]);
        assert_eq!(
            ids("2024-05-08 For the patch! April 2024 Rewards [103853607]"),
            vec!["103853607"]
        );
        assert!(ids("100%_off").is_empty());
        let by_creator = core
            .search_stored_posts(SiteId::Pawchive, Some(("patreon", "other")), "patch", 0)
            .unwrap();
        assert!(by_creator.items.is_empty());
    }

    #[test]
    fn favorites_list_hides_followed_and_blacklisted() {
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db.clone(),
            http,
            Settings::default(),
            crate::storage::Dirs::for_test(&tmp),
        ));
        let conn = db.conn().unwrap();
        for (i, id) in ["a", "b", "c"].iter().enumerate() {
            conn.execute(
                "INSERT INTO site_favorites (site, kind, service, creator_id, post_id, position, data, fetched_at)
                 VALUES ('pawchive', 'creator', 'patreon', ?1, '', ?2, ?3, ?4)",
                params![id, i as i64, serde_json::to_string(&creator(id)).unwrap(), now()],
            )
            .unwrap();
        }
        assert_eq!(core.favorite_creator_list(None, false).unwrap().len(), 3);

        // Following "a" takes it off the list (but it's still a favorite).
        conn.execute(
            "INSERT INTO subscriptions (site, service, creator_id, name, created_at) VALUES ('pawchive', 'patreon', 'a', 'A', ?1)",
            [now()],
        )
        .unwrap();
        let list = core.favorite_creator_list(None, false).unwrap();
        assert_eq!(
            list.iter()
                .map(|f| f.creator.id.as_str())
                .collect::<Vec<_>>(),
            ["b", "c"]
        );
        let all = core.favorite_creator_list(None, true).unwrap();
        assert_eq!(all.len(), 3);
        assert!(all.iter().find(|f| f.creator.id == "a").unwrap().followed);

        // Blacklisted creators never show.
        conn.execute(
            "INSERT INTO blacklist (site, service, creator_id, name, added_at) VALUES ('pawchive', 'patreon', 'c', 'C', ?1)",
            [now()],
        )
        .unwrap();
        core.load_blacklist().unwrap();
        assert_eq!(core.favorite_creator_list(None, false).unwrap().len(), 1);

        let st = core.favorites_status().unwrap();
        let paw = st.iter().find(|s| s.site == SiteId::Pawchive).unwrap();
        assert_eq!((paw.creators, paw.posts, paw.logged_in), (3, 0, false));
    }
}

fn write_post_metadata(path: &std::path::Path, value: &serde_json::Value) -> Result<()> {
    let parent = path.parent().ok_or_else(|| Error::other("Post metadata needs a folder"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temp, value)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
#[test]
fn concurrent_metadata_writes_only_publish_complete_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("post.json");
    write_post_metadata(&path, &serde_json::json!({"values": vec![0; 1024]})).unwrap();
    std::thread::scope(|tasks| {
        for i in 1..=2 {
            let path = &path;
            tasks.spawn(move || {
                for _ in 0..5 {
                    write_post_metadata(path, &serde_json::json!({"values": vec![i; 1024]})).unwrap();
                }
            });
        }
        for _ in 0..20 {
            let data: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(data["values"].as_array().unwrap().len(), 1024);
        }
    });
}

/// Passwords saved in the post.json (or `{post_id}.json`) beside a downloaded file.
/// The passwords a post.json at `path` lists (when it is this post's).
fn passwords_in_file(path: &std::path::Path, post_id: &str) -> Vec<String> {
    let Ok(body) = std::fs::read(path) else {
        return vec![];
    };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return vec![];
    };
    if v.get("id")
        .and_then(|x| x.as_str())
        .is_some_and(|id| id != post_id)
    {
        return vec![];
    }
    v.get("passwords")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn passwords_from_metadata(file: &std::path::Path, post_id: &str) -> Vec<String> {
    let Some(dir) = file.parent() else {
        return vec![];
    };
    let names = [
        "post.json".to_string(),
        format!("{}.json", paths::sanitize(post_id)),
    ];
    for name in names {
        let Ok(body) = std::fs::read(dir.join(&name)) else {
            continue;
        };
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) else {
            continue;
        };
        if v.get("id")
            .and_then(|x| x.as_str())
            .is_some_and(|id| id != post_id)
        {
            continue;
        }
        let pws: Vec<String> = v
            .get("passwords")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if !pws.is_empty() {
            return pws;
        }
    }
    vec![]
}

#[cfg(test)]
mod metadata_password_tests {
    #[test]
    fn reads_passwords_from_post_json() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_path_buf();
        std::fs::write(
            dir.join("post.json"),
            r#"{"id":"42","passwords":["hunter2"]}"#,
        )
        .unwrap();
        assert_eq!(
            super::passwords_from_metadata(&dir.join("a.zip"), "42"),
            vec!["hunter2"]
        );
        // Another post's metadata is not used.
        assert!(super::passwords_from_metadata(&dir.join("a.zip"), "43").is_empty());
    }
}

/// Add files a post links to on other hosts to its file list, leaving out
/// ones the post already has (same URL, same SHA-256 or MD5, or exactly the
/// same size and name; see `external::same_name`).
pub(crate) fn merge_external_files(p: &mut Post, found: Vec<crate::external::ExtFile>) {
    for f in crate::external::dedupe(found) {
        if p.files.iter().any(|x| {
            x.url == f.url
                || f.same_hash(x.sha256.as_deref(), x.md5.as_deref())
                || (f.size.is_some_and(|s| s > 0) && x.size == f.size && f.may_be_same(f.host, &x.name))
        }) {
            continue;
        }
        p.files.push(MediaFile {
            kind: MediaKind::from_name(&f.name),
            url: f.url,
            preview_only: false,
            alternates: vec![],
            name: f.name,
            thumb_url: None,
            thumbhash: None,
            sha256: f.sha256,
            md5: f.md5,
            uploaded: f.uploaded,
            size: f.size,
            width: None,
            height: None,
            duration_ms: None,
        });
    }
}

/// What of a post goes to Hydrus (tags, notes, dates): when it changes,
/// the post's files are sent again.
fn hydrus_relevant(p: &Post) -> (String, Vec<String>, String, i64, i64, usize, Option<String>) {
    (
        p.title.clone(),
        p.tags.clone(),
        if p.is_detail {
            p.html.clone().unwrap_or_else(|| p.text.clone())
        } else {
            String::new()
        },
        p.published,
        p.added,
        p.revisions.len(),
        p.creator_name.clone(),
    )
}

#[cfg(test)]
#[test]
fn deleting_one_library_entry_preserves_another_sites_shared_file() {
    let temp = tempfile::tempdir().unwrap();
    let tmp = temp.path().to_path_buf();
    let dest = tmp.join("shared.png");
    std::fs::write(&dest, b"keep this").unwrap();
    let app = tauri::test::mock_app();
    let db = Db::open(&tmp.join("test.db")).unwrap();
    let http = Arc::new(Http::new(db.clone()).unwrap());
    let core = Core::new(app.handle().clone(), db.clone(), http, Settings::default(), crate::storage::Dirs::for_test(&tmp));
    let conn = db.conn().unwrap();
    for (site, url) in [("kemono", "one"), ("pawchive", "two")] {
        conn.execute(
            "INSERT INTO library_files (site,service,creator_id,post_id,url,dest,name,size,completed_at)
             VALUES (?1,'patreon','creator','post',?2,?3,'shared.png',9,0)",
            params![site, url, dest.to_string_lossy()],
        ).unwrap();
        conn.execute(
            "INSERT INTO downloads (site,service,creator_id,creator_name,post_id,url,dest,name,status,created_at,updated_at)
             VALUES (?1,'patreon','creator','Creator','post',?2,?3,'shared.png','done',0,0)",
            params![site, url, if site == "pawchive" { dest.clone() } else { tmp.join("alternate.png") }.to_string_lossy()],
        ).unwrap();
    }
    let id: i64 = conn.query_row("SELECT id FROM library_files WHERE site='kemono'", [], |r| r.get(0)).unwrap();
    core.delete_library_file(id).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"keep this");
    for table in ["library_files", "downloads"] {
        let remaining: String = conn.query_row(&format!("SELECT site FROM {table}"), [], |r| r.get(0)).unwrap();
        assert_eq!(remaining, "pawchive");
        let n: i64 = conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }
    drop(conn);
    drop(core);
    drop(db);
}

#[cfg(test)]
mod paged_list_tests {
    use std::sync::Arc;

    use parking_lot::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::Core;
    use crate::db::Db;
    use crate::http::Http;
    use crate::settings::Settings;
    use crate::sites::SiteId;

    /// The fake site's creators as (id, contentUpdated), the requested
    /// offsets, and an offset that fails once.
    #[derive(Default)]
    struct Site {
        creators: Vec<(String, i64)>,
        asked: Vec<i64>,
        /// Fails this offset until the run gives up (the client retries).
        fail_at: Option<i64>,
    }

    async fn server(site: Arc<Mutex<Site>>) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let site = site.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let line = req.lines().next().unwrap_or("").to_string();
                    assert!(line.contains("sort=updated") && line.contains("content=imported"), "{line}");
                    let o: i64 = line
                        .split("o=")
                        .nth(1)
                        .and_then(|r| r.split(['&', ' ']).next())
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    let (status, body) = {
                        let mut s = site.lock();
                        s.asked.push(o);
                        if s.fail_at == Some(o) {
                            ("500 Internal Server Error", "{}".to_string())
                        } else {
                            let mut all = s.creators.clone();
                            all.sort_by(|a, b| b.1.cmp(&a.1));
                            let page: Vec<_> = all
                                .iter()
                                .skip(o as usize)
                                .take(50)
                                .map(|(id, t)| {
                                    serde_json::json!({"id": id, "name": id, "service": "onlyfans", "contentUpdated": t, "updated": t})
                                })
                                .collect();
                            ("200 OK", serde_json::json!({"total": all.len(), "creators": page}).to_string())
                        }
                    };
                    let _ = sock
                        .write_all(
                            format!(
                                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                });
            }
        });
        port
    }

    fn count(core: &Core) -> i64 {
        core.db
            .conn()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM creators WHERE site = 'cumst'", [], |r| r.get(0))
            .unwrap()
    }

    /// The first pass reads every page, picks up where it stopped after a
    /// failure, and later runs only read the new pages at the top.
    #[tokio::test(flavor = "multi_thread")]
    async fn creator_list_loads_resumes_and_catches_up() {
        let site = Arc::new(Mutex::new(Site {
            creators: (0..120).map(|i| (format!("c{i}"), 1_000_000 + i * 600)).collect(),
            fail_at: Some(100),
            ..Default::default()
        }));
        let port = server(site.clone()).await;
        let temp = tempfile::tempdir().unwrap();
        let tmp = temp.path().to_path_buf();
        let app = tauri::test::mock_app();
        let db = Db::open(&tmp.join("t.db")).unwrap();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let mut settings = Settings {
            download_root: tmp.join("dl").to_string_lossy().into_owned(),
            ..Default::default()
        };
        settings
            .base_urls
            .insert("cumst".into(), format!("http://127.0.0.1:{port}"));
        settings.site_limits.insert(
            "cumst".into(),
            crate::settings::SiteLimits {
                max_files: 1,
                file_gap_ms: 50,
                api_gap_ms: 50,
            },
        );
        http.apply_settings(&settings);
        let core = Arc::new(Core::new(
            app.handle().clone(),
            db,
            http,
            settings,
            crate::storage::Dirs::for_test(&tmp),
        ));
        let status = |core: &Core| {
            core.index_status()
                .unwrap()
                .into_iter()
                .find(|s| s.site == SiteId::Cumst)
                .unwrap()
        };

        // Stops at the third page (a server error), with its place saved.
        assert!(core.load_creator_pages(SiteId::Cumst).await.is_err());
        assert_eq!(count(&core), 100);
        assert!(!status(&core).complete);
        assert_eq!(status(&core).total, Some(120));

        // Resumes a page back and finishes.
        {
            let mut s = site.lock();
            s.asked.clear();
            s.fail_at = None;
        }
        core.load_creator_pages(SiteId::Cumst).await.unwrap();
        assert_eq!(count(&core), 120);
        assert!(status(&core).complete);
        // The catch-up reads the top page (nothing new below it), then the
        // first pass goes on from a page before where it stopped.
        assert_eq!(site.lock().asked, vec![0, 50, 100]);

        // Three new creators and one old one updated: only the top page.
        {
            let mut s = site.lock();
            s.asked.clear();
            for i in 0..3 {
                s.creators.push((format!("new{i}"), 2_000_000 + i));
            }
            s.creators[5].1 = 2_000_100;
        }
        core.load_creator_pages(SiteId::Cumst).await.unwrap();
        assert_eq!(count(&core), 123);
        assert_eq!(site.lock().asked, vec![0]);
        let updated: i64 = core
            .db
            .conn()
            .unwrap()
            .query_row(
                "SELECT updated FROM creators WHERE site = 'cumst' AND id = 'c5'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(updated, 2_000_100);
    }
}

#[cfg(test)]
mod user_db_timing {
    use super::*;
    /// Booru cache export and import on a copy of a real database. Run by hand.
    #[test]
    #[ignore]
    fn booru_share() {
        let Ok(path) = std::env::var("STASHDDL_TIMING_DB") else { return };
        let path = std::path::PathBuf::from(path);
        let db = Db::open(&path).unwrap();
        let tmp = path.parent().unwrap().join("dirs");
        std::fs::create_dir_all(&tmp).unwrap();
        let settings = Settings::load(&db, "/nonexistent").unwrap();
        let app = tauri::test::mock_app();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Core::new(app.handle().clone(), db.clone(), http, settings, crate::storage::Dirs::for_test(&tmp));
        let out = path.parent().unwrap().join("booru-cache");
        let t = std::time::Instant::now();
        let m = core.export_booru_cache(&out, None).unwrap();
        println!("export: {:?}", t.elapsed());
        for p in &m.packs {
            println!("  {:<14} {:>7} posts {:>6} tags {:>8} bytes", p.booru.as_deref().unwrap_or("all"), p.posts, p.tags, p.files.iter().map(|f| f.bytes).sum::<u64>());
        }
        // Importing its own export adds nothing.
        let t = std::time::Instant::now();
        let all = m.packs.iter().find(|p| p.booru.is_none()).unwrap();
        for f in &all.files {
            assert_eq!(core.import_booru_pack(&out.join(&f.file)).unwrap(), 0);
        }
        println!("import all shards: {:?}", t.elapsed());
    }

    /// File rules to blacklist on a copy of a real database. Run by hand.
    #[test]
    #[ignore]
    fn rule_blocks() {
        let Ok(path) = std::env::var("STASHDDL_TIMING_DB") else { return };
        let path = std::path::PathBuf::from(path);
        let db = Db::open(&path).unwrap();
        let tmp = path.parent().unwrap().join("dirs");
        std::fs::create_dir_all(&tmp).unwrap();
        let settings = Settings::load(&db, "/nonexistent").unwrap();
        let app = tauri::test::mock_app();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Core::new(app.handle().clone(), db.clone(), http, settings, crate::storage::Dirs::for_test(&tmp));
        let t = std::time::Instant::now();
        core.sync_all_rule_blocks().unwrap();
        println!("sync_all_rule_blocks: {:?}", t.elapsed());
        let conn = db.conn().unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM blocked_files WHERE source = 'rule'", [], |r| r.get(0)).unwrap();
        let m: i64 = conn.query_row("SELECT COUNT(*) FROM blocked_files WHERE source = 'rule' AND md5 IS NOT NULL", [], |r| r.get(0)).unwrap();
        println!("rule rows: {n}, with md5: {m}");
        let mut st = conn.prepare("SELECT site, creator_id, COUNT(*) FROM blocked_files WHERE source = 'rule' GROUP BY 1, 2").unwrap();
        for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))).unwrap().flatten() {
            println!("  {r:?}");
        }
        let on_boorus: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM blocked_files x JOIN booru_posts b ON (b.sha256 = x.sha256 OR (x.md5 IS NOT NULL AND b.md5 = x.md5)) WHERE x.source = 'rule'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        println!("rule-blocked files on boorus: {on_boorus}");
        // The preview of the first creator's saved rules: nothing to change.
        let (s, sv, id): (String, String, String) =
            conn.query_row("SELECT site, service, creator_id FROM creator_filters LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        drop(st);
        drop(conn);
        let site = SiteId::parse(&s).unwrap();
        let rules = core.creator_filter(site, &sv, &id).unwrap();
        let p = core.filter_preview(site, &sv, &id, &rules, false, false).unwrap();
        println!("preview of saved rules: +{} -{}", p.block_add, p.block_remove);
        let p = core.filter_preview(site, &sv, &id, &[], false, false).unwrap();
        println!("preview with no rules: +{} -{}", p.block_add, p.block_remove);
    }

    /// Times the slow pages against a copy of a real database
    /// (STASHDDL_TIMING_DB). Run by hand.
    #[test]
    #[ignore]
    fn time_pages() {
        let Ok(path) = std::env::var("STASHDDL_TIMING_DB") else { return };
        let path = std::path::PathBuf::from(path);
        let t = std::time::Instant::now();
        let db = Db::open(&path).unwrap();
        println!("open+migrate: {:?}", t.elapsed());
        let tmp = path.parent().unwrap().join("dirs");
        std::fs::create_dir_all(&tmp).unwrap();
        let settings = Settings::load(&db, "/nonexistent").unwrap();
        let app = tauri::test::mock_app();
        let http = Arc::new(Http::new(db.clone()).unwrap());
        let core = Core::new(app.handle().clone(), db.clone(), http, settings, crate::storage::Dirs::for_test(&tmp));
        for round in 0..2 {
            if round == 1 {
                // As after a restart: only what the database kept.
                core.group_stats_kept.lock().clear();
                LIBRARY_PAGES.lock().clear();
                LIBRARY_FULL.lock().clear();
            }
            let t = std::time::Instant::now();
            let n = core.managed_creators().unwrap().len();
            println!("[{round}] managed_creators: {n} in {:?}", t.elapsed());
            let t = std::time::Instant::now();
            let n = core.subscriptions().unwrap().len();
            println!("[{round}] subscriptions: {n} in {:?}", t.elapsed());
            let t = std::time::Instant::now();
            let p = core.library_search(&LibraryQuery::default(), 0, 60).unwrap();
            println!("[{round}] library_search: {} in {:?}", p.items.len(), t.elapsed());
            let t = std::time::Instant::now();
            let p = core.library_search(&LibraryQuery::default(), 60, 60).unwrap();
            println!("[{round}] library_search page 2: {} of {:?} in {:?}", p.items.len(), p.total, t.elapsed());
            let t = std::time::Instant::now();
            let p = core.library_search(&LibraryQuery { sort: "published".into(), ..Default::default() }, 0, 60).unwrap();
            println!("[{round}] library_search published: {} in {:?}", p.items.len(), t.elapsed());
            let t = std::time::Instant::now();
            let p = core.library_search(&LibraryQuery { sort: "published".into(), ..Default::default() }, 60, 60).unwrap();
            println!("[{round}] library_search published page 2: {} in {:?}", p.items.len(), t.elapsed());
            let t = std::time::Instant::now();
            let keys = core.library_boorus().unwrap();
            println!("[{round}] library_boorus: {} in {:?}", keys.len(), t.elapsed());
            let t = std::time::Instant::now();
            let p = core.library_search(&LibraryQuery { boorus: "only".into(), ..Default::default() }, 0, 60).unwrap();
            println!("[{round}] library_search boorus only: {} of {:?} in {:?}", p.items.len(), p.total, t.elapsed());
            for k in keys.iter().take(3) {
                let t = std::time::Instant::now();
                let q = LibraryQuery { site: Some(format!("booru:{}", k.key())), ..Default::default() };
                let p = core.library_search(&q, 0, 60).unwrap();
                println!("[{round}] library_search booru:{}: {} of {:?} in {:?}", k.key(), p.items.len(), p.total, t.elapsed());
            }
        }
    }
}

fn host_uses_api_key(host: &str) -> bool {
    matches!(host, crate::external::GOFILE | crate::external::PIXELDRAIN)
}
