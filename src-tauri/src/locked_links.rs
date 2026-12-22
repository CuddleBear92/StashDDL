//! Report explicit protected-link failures, without exposing URLs or passwords.
use crate::{core::Core, error::{Error, Result}, sites::Post};
use r2d2_sqlite::rusqlite::params;
use serde::Serialize;
use tauri::Emitter;

pub(crate) fn password_failure(message: &str) -> Option<(&'static str, &'static str)> {
    if crate::external::gofile_cached_password_error(message) {
        let reason = if matches!(message, "this Gofile link has a password" | "Gofile: error-passwordRequired") {
            "Password not found"
        } else {
            "Known passwords rejected"
        };
        return Some(("Gofile", reason));
    }
    let (host, reason) = match message {
        "MEGA: this share needs its link password" => ("MEGA", "Password not found"),
        "MEGA: none of the post’s passwords unlocked this share" => ("MEGA", "Known passwords rejected"),
        "this Workupload link has a password" => ("Workupload", "Password not found"),
        "this Workupload link has a password, and none of the post's passwords open it" => ("Workupload", "Known passwords rejected"),
        "this Catbox Cloud pack has a password" => ("Catbox Cloud", "Password not found"),
        "this Catbox Cloud pack has a password, and none of the post's passwords open it" => ("Catbox Cloud", "Known passwords rejected"),
        "this files.fm link has a password" => ("files.fm", "Password not found"),
        "this files.fm link has a password, and none of the post's passwords open it" => ("files.fm", "Known passwords rejected"),
        "This Filen share has a password; open it in Filen." => ("Filen", "Password entry not supported"),
        _ => return None,
    };
    Some((host, reason))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LockedPost {
    site: String,
    service: String,
    creator_id: String,
    post_id: String,
    title: String,
    creator_name: String,
    host: &'static str,
    reason: &'static str,
}

impl Core {
    pub(crate) fn note_locked_link(&self, post: &Post, link: &str, error: Option<&Error>) {
        if error.is_some_and(|e| password_failure(&e.to_string()).is_none()) { return; }
        let Ok(conn) = self.db.conn() else { return };
        let changed = match error {
            Some(_) => conn.execute(
                "INSERT OR IGNORE INTO locked_link_posts(link,site,service,creator_id,post_id)
                 VALUES (?1,?2,?3,?4,?5)",
                params![link, post.site.as_str(), post.service, post.creator_id, post.id],
            ),
            None => conn.execute("DELETE FROM locked_link_posts WHERE link = ?1", [link]),
        };
        if changed.is_ok_and(|n| n > 0) {
            let _ = self.app.emit("locked-link-posts-changed", ());
        }
    }

    pub(crate) fn locked_link_posts(&self) -> Result<Vec<LockedPost>> {
        let conn = self.db.conn()?;
        list_locked_posts(&conn)
    }
}

fn list_locked_posts(conn: &rusqlite::Connection) -> Result<Vec<LockedPost>> {
        let mut st = conn.prepare(
            "SELECT DISTINCT l.site,l.service,l.creator_id,l.post_id,
                    COALESCE(p.title,l.post_id), COALESCE(c.display_name,c.name,l.creator_id), e.error
             FROM locked_link_posts l JOIN external_links e ON e.link=l.link
             LEFT JOIN posts p ON p.site=l.site AND p.service=l.service AND p.creator_id=l.creator_id AND p.id=l.post_id
             LEFT JOIN creators c ON c.site=l.site AND c.service=l.service AND c.id=l.creator_id
             WHERE e.files IS NULL AND e.error IS NOT NULL
             ORDER BY l.site,l.service,l.creator_id,l.post_id"
        )?;
        let mut rows = st.query([])?;
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        while let Some(r) = rows.next()? {
            let message: String = r.get(6)?;
            if let Some((host, reason)) = password_failure(&message) {
                let post = LockedPost {
                    site: r.get(0)?, service: r.get(1)?, creator_id: r.get(2)?,
                    post_id: r.get(3)?, title: r.get(4)?, creator_name: r.get(5)?,
                    host, reason,
                };
                if seen.insert((post.site.clone(), post.service.clone(), post.creator_id.clone(), post.post_id.clone(), host, reason)) {
                    out.push(post);
                }
            }
        }
        Ok(out)
}

#[cfg(test)]
mod tests {
    use super::password_failure;

    #[test]
    fn cached_results_keep_only_unresolved_post_references() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db.execute_batch(
            "INSERT INTO locked_link_posts VALUES
              ('a','pawchive','patreon','1','10'), ('b','pawchive','patreon','1','10'),
              ('c','kemono','patreon','2','20'), ('d','pawchive','patreon','1','30');
             INSERT INTO external_links(link,files,error,fetched_at) VALUES
              ('a',NULL,'MEGA: this share needs its link password',1),
              ('b',NULL,'MEGA: this share needs its link password',1),
              ('c','[]',NULL,1), ('d',NULL,'timeout',1);"
        ).unwrap();
        let rows = super::list_locked_posts(&db).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].post_id, "10");
        assert_eq!(rows[0].reason, "Password not found");
        // A resolved share disappears and no network operation is involved.
        db.execute("UPDATE external_links SET files='[]',error=NULL WHERE link IN ('a','b')", []).unwrap();
        assert!(super::list_locked_posts(&db).unwrap().is_empty());
    }

    #[test]
    fn only_explicit_password_failures_are_flagged() {
        assert_eq!(password_failure("MEGA: this share needs its link password"), Some(("MEGA", "Password not found")));
        assert_eq!(password_failure("MEGA: none of the post’s passwords unlocked this share"), Some(("MEGA", "Known passwords rejected")));
        assert!(password_failure("Gofile: error-passwordWrong").is_some());
        assert!(password_failure("This Filen share has a password; open it in Filen.").is_some());
        for error in ["timeout", "MEGA: wrong email or password", "Filen declined the request. The share may be unavailable or password-protected.", "not found", "HTTP 429"] {
            assert!(password_failure(error).is_none());
        }
    }
}
