//! Files and posts the user blocked ("Never download this file / post").
//!
//! A file is blocked by its SHA-256 everywhere (every post, creator and
//! site), and by its URL in its post (deleted_files) for when the hash isn't
//! known before downloading. Boorus give an MD5 instead: a blocked file's
//! MD5 is learned when any copy of it is downloaded (and dropped), and from
//! then on every booru blocks it before downloading. A blacklisted booru
//! post (`booru_blocked`, by MD5) blocks the file on the sites the same way.
//! Skip lines of a creator's file rules block the files they skip (source
//! 'rule'), kept in step when the rules change. A post is blocked by its platform post ID, so
//! the same post is blocked on every mirror site.

use std::collections::HashSet;

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::core::Core;
use crate::db::now;
use crate::error::Result;
use crate::sites::SiteId;

/// Skip reasons (the post page shows these files as blocked).
pub const BLOCKED_FILE: &str = "blocked by you";
pub const BLOCKED_POST: &str = "post blocked by you";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedFile {
    pub sha256: String,
    pub name: String,
    pub site: Option<String>,
    pub service: Option<String>,
    pub creator_id: Option<String>,
    pub post_id: Option<String>,
    pub url: Option<String>,
    /// "you", or "hydrus:<client name>" (deleted there).
    pub source: String,
    pub added_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedPost {
    pub site: String,
    pub service: String,
    pub creator_id: String,
    pub post_id: String,
    pub title: String,
    pub added_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Blocks {
    pub files: Vec<BlockedFile>,
    pub posts: Vec<BlockedPost>,
}

impl Core {
    /// Resolve the selected URL on its cached owning mirror, not the page's frame.
    pub fn block_viewer_attachment(&self, site: SiteId, service: &str, creator_id: &str,
        post_id: &str, url: &str, merged: bool) -> Result<()> {
        let copies = if merged { self.creator_copies(site, service, creator_id) } else { vec![(site, creator_id.into())] };
        for (source, cid) in copies {
            let file = {
                let conn = self.db.conn()?;
                let Some(post) = Self::cached_post_on(&conn, source, service, &cid, post_id)? else { continue; };
                self.with_cached_extras(&conn, post).files.into_iter().find(|f| f.url == url)
            };
            let Some(file) = file else { continue; };
            // Prevent the queue claiming this source while recording the block.
            let _dispatch = self.paused_download_sources.lock();
            let busy: bool = self.db.conn()?.query_row(
                "SELECT EXISTS(SELECT 1 FROM downloads WHERE status='active'
                     AND ((site=?1 AND service=?2 AND creator_id=?3 AND post_id=?4 AND url=?5)
                         OR (?6 IS NOT NULL AND sha256=?6 COLLATE NOCASE)))
                     OR EXISTS(SELECT 1 FROM library_files WHERE site=?1 AND service=?2 AND creator_id=?3 AND post_id=?4 AND url=?5 AND missing_at IS NULL)",
                params![source.as_str(), service, cid, post_id, url, file.sha256], |r| r.get(0),
            )?;
            if busy {
                return Err(crate::error::Error::other("This attachment is downloading or already saved. Pause it or reopen the viewer first."));
            }
            return self.block_file(source, service, &cid, post_id, url, &file.name, file.sha256);
        }
        Err(crate::error::Error::NotFound)
    }

    /// Never download this file: by its hash anywhere, and by its URL in
    /// this post. Queued downloads of it are dropped.
    #[allow(clippy::too_many_arguments)]
    pub fn block_file(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
        url: &str,
        name: &str,
        sha256: Option<String>,
    ) -> Result<()> {
        let conn = self.db.conn()?;
        let sha = sha256
            .filter(|h| h.len() == 64)
            .or_else(|| crate::download::sha_in_path(url))
            .or_else(|| {
                // A hash the site or a booru gave when it was queued.
                conn.query_row(
                    "SELECT sha256 FROM downloads WHERE site = ?1 AND service = ?2 AND post_id = ?3
                       AND url = ?4 AND sha256 IS NOT NULL",
                    params![site.as_str(), service, post_id, url],
                    |r| r.get(0),
                )
                .optional()
                .ok()
                .flatten()
            })
            .map(|h: String| h.to_ascii_lowercase());
        if let Some(h) = &sha {
            // Its MD5 too, when a copy was downloaded: boorus block it then.
            let md5: Option<String> = conn
                .query_row(
                    "SELECT lower(md5) FROM library_files WHERE sha256 = ?1 COLLATE NOCASE AND md5 IS NOT NULL LIMIT 1",
                    [h],
                    |r| r.get(0),
                )
                .optional()?;
            conn.execute(
                "INSERT OR REPLACE INTO blocked_files
                   (sha256, name, site, service, creator_id, post_id, url, source, added_at, md5)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'you', ?8, ?9)",
                params![h, name, site.as_str(), service, creator_id, post_id, url, now(), md5],
            )?;
        }
        conn.execute(
            "INSERT OR REPLACE INTO deleted_files
               (site, service, creator_id, post_id, url, name, sha256, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![site.as_str(), service, creator_id, post_id, url, name, sha, now()],
        )?;
        conn.execute(
            "DELETE FROM downloads WHERE status IN ('queued', 'failed', 'paused')
               AND ((site = ?1 AND service = ?2 AND post_id = ?3 AND url = ?4)
                    OR (?5 IS NOT NULL AND sha256 = ?5 COLLATE NOCASE))",
            params![site.as_str(), service, post_id, url, sha],
        )?;
        drop(conn);
        log::info!("blocked {name} ({})", sha.as_deref().unwrap_or("by its link"));
        self.emit_downloads_changed();
        Ok(())
    }

    /// Allow a blocked file again (its post's "deleted" mark goes too), on
    /// the sites and the boorus.
    pub fn unblock_file(&self, sha256: &str) -> Result<()> {
        let conn = self.db.conn()?;
        let md5: Option<String> = conn
            .query_row("SELECT md5 FROM blocked_files WHERE sha256 = ?1 COLLATE NOCASE", [sha256], |r| r.get(0))
            .optional()?
            .flatten();
        if let Some(m) = &md5 {
            conn.execute("DELETE FROM booru_blocked WHERE md5 = ?1 COLLATE NOCASE", [m])?;
        }
        conn.execute("DELETE FROM blocked_files WHERE sha256 = ?1 COLLATE NOCASE", [sha256])?;
        conn.execute("DELETE FROM deleted_files WHERE sha256 = ?1 COLLATE NOCASE", [sha256])?;
        Ok(())
    }

    /// Block files by hash (deleted in Hydrus), with what the library knows
    /// of them.
    pub(crate) fn block_hashes(&self, hashes: &[String], source: &str) -> Result<usize> {
        let conn = self.db.conn()?;
        let mut n = 0;
        for h in hashes.iter().filter(|h| h.len() == 64) {
            let info: Option<(String, String, String, String, String, String)> = conn
                .query_row(
                    "SELECT name, site, service, creator_id, post_id, COALESCE(original_url, url)
                     FROM library_files WHERE sha256 = ?1 COLLATE NOCASE LIMIT 1",
                    [h],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                )
                .optional()?;
            let (name, site, service, creator, post, url) = match info {
                Some((a, b, c, d, e, f)) => (a, Some(b), Some(c), Some(d), Some(e), Some(f)),
                None => (String::new(), None, None, None, None, None),
            };
            n += conn.execute(
                "INSERT OR IGNORE INTO blocked_files
                   (sha256, name, site, service, creator_id, post_id, url, source, added_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![h.to_ascii_lowercase(), name, site, service, creator, post, url, source, now()],
            )?;
        }
        Ok(n)
    }

    /// Never download this post, on any mirror site. Queued downloads of it
    /// are dropped.
    pub fn block_post(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
        post_id: &str,
        title: &str,
    ) -> Result<()> {
        let conn = self.db.conn()?;
        conn.execute(
            "INSERT OR REPLACE INTO blocked_posts (service, post_id, site, creator_id, title, added_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![service, post_id, site.as_str(), creator_id, title, now()],
        )?;
        conn.execute(
            "DELETE FROM downloads WHERE service = ?1 AND post_id = ?2
               AND status IN ('queued', 'failed', 'paused')",
            params![service, post_id],
        )?;
        drop(conn);
        log::info!("blocked post {service}/{post_id}");
        self.emit_downloads_changed();
        Ok(())
    }

    /// Allow a blocked post again: bulk downloads look at it again.
    pub fn unblock_post(&self, service: &str, post_id: &str) -> Result<()> {
        let conn = self.db.conn()?;
        conn.execute(
            "DELETE FROM blocked_posts WHERE service = ?1 AND post_id = ?2",
            params![service, post_id],
        )?;
        conn.execute(
            "DELETE FROM handled_posts WHERE service = ?1 AND post_id = ?2",
            params![service, post_id],
        )?;
        Ok(())
    }

    pub fn blocks(&self) -> Result<Blocks> {
        let conn = self.db.conn()?;
        let mut st = conn.prepare(
            "SELECT sha256, name, site, service, creator_id, post_id, url, source, added_at
             FROM blocked_files ORDER BY added_at DESC",
        )?;
        let files = st
            .query_map([], |r| {
                Ok(BlockedFile {
                    sha256: r.get(0)?,
                    name: r.get(1)?,
                    site: r.get(2)?,
                    service: r.get(3)?,
                    creator_id: r.get(4)?,
                    post_id: r.get(5)?,
                    url: r.get(6)?,
                    source: r.get(7)?,
                    added_at: r.get(8)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        let mut st = conn.prepare(
            "SELECT site, service, creator_id, post_id, title, added_at
             FROM blocked_posts ORDER BY added_at DESC",
        )?;
        let posts = st
            .query_map([], |r| {
                Ok(BlockedPost {
                    site: r.get(0)?,
                    service: r.get(1)?,
                    creator_id: r.get(2)?,
                    post_id: r.get(3)?,
                    title: r.get(4)?,
                    added_at: r.get(5)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(Blocks { files, posts })
    }

    pub fn post_blocked(&self, service: &str, post_id: &str) -> bool {
        self.db
            .conn()
            .ok()
            .and_then(|c| {
                c.query_row(
                    "SELECT 1 FROM blocked_posts WHERE service = ?1 AND post_id = ?2",
                    params![service, post_id],
                    |_| Ok(()),
                )
                .optional()
                .ok()
                .flatten()
            })
            .is_some()
    }

    /// A file blocked by its MD5 (learned from a downloaded copy, or a
    /// blacklisted booru post).
    pub fn md5_blocked(&self, md5: &str) -> bool {
        self.db.conn().ok().is_some_and(|c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM blocked_files WHERE md5 = ?1 COLLATE NOCASE)
                     OR EXISTS(SELECT 1 FROM booru_blocked WHERE md5 = ?1 COLLATE NOCASE)",
                [md5],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(false)
        })
    }

    /// A finished download that is a blocked file, by either hash: its
    /// SHA-256. The list learns the hash it didn't have, so the file is
    /// blocked before downloading from then on (boorus by MD5, sites by
    /// SHA-256).
    pub(crate) fn blocked_download(
        &self,
        sha: Option<&str>,
        md5: Option<&str>,
        name: &str,
        of: (&str, &str, &str),
    ) -> Option<String> {
        let conn = self.db.conn().ok()?;
        self.blocked_download_on(&conn, sha, md5, name, of)
    }

    pub(crate) fn blocked_download_on(&self, conn: &crate::db::Conn, sha: Option<&str>, md5: Option<&str>, name: &str, of: (&str, &str, &str)) -> Option<String> {
        let sha = sha.map(str::to_ascii_lowercase);
        let md5 = md5.map(str::to_ascii_lowercase);
        if let Some(h) = &sha {
            if self.blocked_for(conn, h, of) {
                if let Some(m) = &md5 {
                    let _ = conn.execute(
                        "UPDATE blocked_files SET md5 = ?2 WHERE sha256 = ?1 COLLATE NOCASE AND md5 IS NULL",
                        params![h, m],
                    );
                }
                return Some(h.clone());
            }
        }
        let m = md5.as_deref()?;
        // Blocked by MD5: on the list by another copy, or a booru post.
        let listed: Option<String> = conn
            .prepare_cached("SELECT sha256 FROM blocked_files WHERE md5 = ?1 COLLATE NOCASE LIMIT 1").ok()?
            .query_row([m], |r| r.get(0))
            .optional()
            .ok()
            .flatten();
        let source = match listed {
            Some(h) if self.blocked_for(conn, &h, of) => "file".to_string(),
            Some(_) => return None,
            None => conn
                .prepare_cached("SELECT 'booru' FROM booru_blocked WHERE md5 = ?1 COLLATE NOCASE LIMIT 1").ok()?
                .query_row([m], |r| r.get(0))
                .optional()
                .ok()
                .flatten()?,
        };
        if source == "file" {
            return Some(sha.unwrap_or_else(|| m.to_string()));
        }
        if let Some(h) = &sha {
            let _ = conn.execute(
                "INSERT OR IGNORE INTO blocked_files (sha256, name, source, added_at, md5) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![h, name, source, now(), m],
            );
        }
        Some(sha.unwrap_or_else(|| m.to_string()))
    }

    /// Whether a blocked hash applies to a file of this post's creator
    /// (site, service, creator ID): a file rule's block doesn't apply to
    /// its own creator, whose rules decide there (a skipped version still
    /// downloads when the kept one fails for good).
    fn blocked_for(&self, conn: &crate::db::Conn, sha: &str, of: (&str, &str, &str)) -> bool {
        let row: Option<(String, Option<String>, Option<String>, Option<String>)> = conn
            .prepare_cached("SELECT source, site, service, creator_id FROM blocked_files WHERE sha256 = ?1 COLLATE NOCASE")
            .and_then(|mut st| st.query_row(
                [sha],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            ))
            .optional()
            .ok()
            .flatten();
        let Some((source, site, service, creator)) = row else { return false };
        if source != "rule" || service.as_deref() != Some(of.1) {
            return true;
        }
        let (Some(site), Some(creator)) = (site, creator) else { return true };
        let Ok(own) = SiteId::parse(of.0) else { return true };
        let group = self.creator_group(own, of.1, of.2).unwrap_or_else(|_| vec![(own, of.2.to_string())]);
        !group.iter().any(|(s, id)| s.as_str() == site && *id == creator)
    }

    /// `hash_blocked` for a file of this post's creator (see `blocked_for`).
    pub fn hash_blocked_for(&self, sha256: &str, of: (&str, &str, &str)) -> bool {
        self.db.conn().is_ok_and(|c| self.blocked_for(&c, sha256, of))
    }

    /// Files of a post that its creator's file rules skip go on the
    /// blacklist when their hash is known (posts fetched after the rules
    /// were saved).
    pub(crate) fn block_rule_skips(&self, post: &crate::sites::Post, skip: &[crate::variants::SkippedFile]) {
        let Ok(conn) = self.db.conn() else { return };
        for f in &post.files {
            if !skip.iter().any(|x| x.url == f.url && x.reason.starts_with(crate::filters::FILTERED)) {
                continue;
            }
            let Some(h) = crate::filters::file_sha(f) else { continue };
            let _ = conn.execute(
                "INSERT OR IGNORE INTO blocked_files
                   (sha256, name, site, service, creator_id, post_id, url, source, added_at, md5)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'rule', ?8,
                   (SELECT md5 FROM library_files WHERE sha256 = ?1 AND md5 IS NOT NULL LIMIT 1))",
                params![h, f.name, post.site.as_str(), post.service, post.creator_id, post.id, f.url, now()],
            );
        }
    }

    pub fn hash_blocked(&self, sha256: &str) -> bool {
        !self.blocked_of(&[sha256.to_string()]).is_empty()
    }

    /// Which of these hashes are blocked (lowercase).
    pub(crate) fn blocked_of(&self, hashes: &[String]) -> HashSet<String> {
        let Ok(conn) = self.db.conn() else {
            return HashSet::new();
        };
        let Ok(mut st) =
            conn.prepare_cached("SELECT 1 FROM blocked_files WHERE sha256 = ?1 COLLATE NOCASE")
        else {
            return HashSet::new();
        };
        hashes
            .iter()
            .filter(|h| st.exists([h.as_str()]).unwrap_or(false))
            .map(|h| h.to_ascii_lowercase())
            .collect()
    }

    /// Files deleted here go to Hydrus's trash too (when that's on); sent
    /// once a client is online.
    pub(crate) fn queue_hydrus_trash(&self, hashes: &[String]) {
        let s = self.settings().hydrus;
        if !s.delete_in_hydrus {
            return;
        }
        let Ok(conn) = self.db.conn() else { return };
        for c in s.clients.iter().filter(|c| c.enabled) {
            for h in hashes.iter().filter(|h| h.len() == 64) {
                let _ = conn.execute(
                    "INSERT OR IGNORE INTO hydrus_to_trash (client_id, sha256, added_at) VALUES (?1, ?2, ?3)",
                    params![c.id, h.to_ascii_lowercase(), now()],
                );
            }
        }
    }

    fn emit_downloads_changed(&self) {
        use tauri::Emitter;
        let _ = self.app.emit("downloads-changed", ());
    }
}
