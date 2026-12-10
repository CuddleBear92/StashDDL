//! Suggest "Hide preview GIFs" for creators who post a GIF next to a video
//! (usually a short preview of it). Worked out from stored posts only, in
//! the background with the version suggestions; nothing changes until the
//! user approves one.

use std::collections::HashSet;

use r2d2_sqlite::rusqlite::{params, OptionalExtension};
use serde::Serialize;
use tauri::Emitter;

use crate::core::Core;
use crate::db::now;
use crate::error::Result;
use crate::sites::SiteId;

/// Posts it takes before the setting is suggested.
const MIN_POSTS: usize = 2;
const NEW: &str = "new";
const NONE: &str = "none";
const DISMISSED: &str = "dismissed";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GifSuggestion {
    pub site: SiteId,
    pub service: String,
    pub creator_id: String,
    pub name: String,
    pub avatar_url: Option<String>,
    /// Posts with a preview GIF, and the GIFs in them.
    pub posts: i64,
    pub gifs: i64,
    /// A few of those posts' titles.
    pub examples: Vec<String>,
}

impl Core {
    fn posts_stored(&self, group: &[(SiteId, String)], service: &str) -> Result<i64> {
        let conn = self.db.conn()?;
        let mut n = 0;
        for (s, id) in group {
            n += conn.query_row(
                "SELECT COUNT(*) FROM posts WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                params![s.as_str(), service, id],
                |r| r.get::<_, i64>(0),
            )?;
        }
        Ok(n)
    }

    fn hides_gifs(&self, group: &[(SiteId, String)], service: &str) -> bool {
        group.iter().any(|(s, id)| {
            self.creator_prefs(*s, service, id)
                .map(|p| p.skip_preview_gifs)
                .unwrap_or(false)
        })
    }

    /// Work out the suggestion for one creator again if its stored posts
    /// changed. Whether there is an open one.
    fn gif_suggestion(&self, site: SiteId, service: &str, creator_id: &str) -> Result<bool> {
        let group = self.creator_group(site, service, creator_id)?;
        if self.hides_gifs(&group, service) {
            return Ok(false);
        }
        let seen = self.posts_stored(&group, service)?;
        let conn = self.db.conn()?;
        let mut cached: Option<(String, i64)> = None;
        for (s, id) in &group {
            cached = conn
                .query_row(
                    "SELECT state, posts_seen FROM gif_suggestions WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                    params![s.as_str(), service, id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if cached.is_some() {
                break;
            }
        }
        drop(conn);
        if let Some((state, n)) = &cached {
            if state == DISMISSED || *n == seen {
                return Ok(state == NEW);
            }
        }
        let mut posts = 0usize;
        let mut gifs = 0usize;
        let mut examples = Vec::new();
        let mut ids = HashSet::new();
        for p in self.group_posts(&group, service)? {
            if !ids.insert(p.id.clone()) {
                continue;
            }
            let n = crate::variants::skipped(&p.files, false, true).len();
            if n > 0 {
                posts += 1;
                gifs += n;
                if examples.len() < 3 {
                    examples.push(p.title.clone());
                }
            }
        }
        let state = if posts >= MIN_POSTS { NEW } else { NONE };
        let conn = self.db.conn()?;
        for (s, id) in &group {
            conn.execute(
                "DELETE FROM gif_suggestions WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                params![s.as_str(), service, id],
            )?;
        }
        conn.execute(
            "INSERT INTO gif_suggestions (site, service, creator_id, state, posts, gifs, examples, posts_seen, checked_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                site.as_str(),
                service,
                creator_id,
                state,
                posts as i64,
                gifs as i64,
                serde_json::to_string(&examples)?,
                seen,
                now()
            ],
        )?;
        Ok(state == NEW)
    }

    /// Look at every one of My creators (each once, over its linked sites).
    /// How many have an open suggestion.
    pub fn check_gif_suggestions(&self) -> Result<usize> {
        let mut done: HashSet<(SiteId, String, String)> = HashSet::new();
        let mut found = 0;
        for (site, service, id) in self.my_creator_keys()? {
            if done.contains(&(site, service.clone(), id.clone())) {
                continue;
            }
            for (s, i) in self.creator_group(site, &service, &id)? {
                done.insert((s, service.clone(), i));
            }
            match self.gif_suggestion(site, &service, &id) {
                Ok(true) => found += 1,
                Ok(false) => {}
                Err(e) => log::warn!("preview GIFs of {service}/{id}: {e}"),
            }
        }
        let _ = self.app.emit("version-suggestions-changed", ());
        Ok(found)
    }

    /// Open suggestions for My creators who don't hide preview GIFs yet,
    /// most posts first.
    pub fn gif_suggestions(&self) -> Result<Vec<GifSuggestion>> {
        let mine: HashSet<(SiteId, String, String)> = self.my_creator_keys()?.into_iter().collect();
        let rows: Vec<(String, String, String, i64, i64, String)> = {
            let conn = self.db.conn()?;
            let mut st = conn.prepare(
                "SELECT site, service, creator_id, posts, gifs, examples FROM gif_suggestions WHERE state = 'new'",
            )?;
            let rows = st
                .query_map([], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                })?
                .flatten()
                .collect();
            rows
        };
        let mut out = Vec::new();
        for (site, service, creator_id, posts, gifs, examples) in rows {
            let Ok(site) = SiteId::parse(&site) else {
                continue;
            };
            let group = self.creator_group(site, &service, &creator_id)?;
            if !group
                .iter()
                .any(|(s, id)| mine.contains(&(*s, service.clone(), id.clone())))
                || self.hides_gifs(&group, &service)
            {
                continue;
            }
            let (name, avatar_url) = {
                let conn = self.db.conn()?;
                self.local_creator_on(&conn, site, &service, &creator_id)?
                    .map(|c| {
                        (
                            c.display_name.clone().unwrap_or(c.name.clone()),
                            c.avatar_url.clone(),
                        )
                    })
                    .unwrap_or_else(|| (creator_id.clone(), None))
            };
            out.push(GifSuggestion {
                site,
                service,
                creator_id,
                name,
                avatar_url,
                posts,
                gifs,
                examples: serde_json::from_str(&examples).unwrap_or_default(),
            });
        }
        out.sort_by(|a, b| b.posts.cmp(&a.posts).then(a.name.cmp(&b.name)));
        Ok(out)
    }

    /// Turn on "Hide preview GIFs" for the creator on all its linked sites.
    pub fn approve_gif_suggestion(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<()> {
        for (s, id) in self.creator_group(site, service, creator_id)? {
            let mut p = self.creator_prefs(s, service, &id)?;
            if !p.skip_preview_gifs {
                p.skip_preview_gifs = true;
                self.set_creator_prefs(s, service, &id, &p)?;
            }
        }
        let _ = self.app.emit("version-suggestions-changed", ());
        Ok(())
    }

    /// Don't suggest it for this creator again.
    pub fn dismiss_gif_suggestion(
        &self,
        site: SiteId,
        service: &str,
        creator_id: &str,
    ) -> Result<()> {
        let group = self.creator_group(site, service, creator_id)?;
        let conn = self.db.conn()?;
        for (s, id) in group {
            conn.execute(
                "UPDATE gif_suggestions SET state = ?4 WHERE site = ?1 AND service = ?2 AND creator_id = ?3",
                params![s.as_str(), service, id, DISMISSED],
            )?;
        }
        let _ = self.app.emit("version-suggestions-changed", ());
        Ok(())
    }
}
