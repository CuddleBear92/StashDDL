//! Earlier versions of a post. Kemono and Coomer keep the versions of a
//! post they imported before (`props.revisions` in the post detail); for
//! every site, the version cached here before the post changed counts too.
//! Only what an earlier version has that the current one doesn't is kept:
//! files (by hash, else name and size), external links and passwords, and
//! the text when it changed.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::sites::{MediaFile, Post};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Revision {
    /// The site's revision id, or `local-<time>` for a version cached here.
    pub id: String,
    /// When the creator last edited that version, if known.
    pub edited: i64,
    /// When the site (or this app) saw that version.
    pub added: i64,
    /// The title, when it was different.
    #[serde(default)]
    pub title: Option<String>,
    /// The text (HTML / plain), when it was different.
    #[serde(default)]
    pub html: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    /// Files only this version has.
    #[serde(default)]
    pub files: Vec<MediaFile>,
    /// External links only this version has.
    #[serde(default)]
    pub links: Vec<String>,
    /// Passwords only this version mentions.
    #[serde(default)]
    pub passwords: Vec<String>,
}

impl Revision {
    fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.text.is_none()
            && self.files.is_empty()
            && self.links.is_empty()
            && self.passwords.is_empty()
    }

    /// Folder name for this version's files, under the post folder's
    /// "Earlier versions".
    pub fn folder(&self) -> String {
        let when = if self.edited > 0 {
            self.edited
        } else {
            self.added
        };
        let date = chrono::DateTime::from_timestamp(when, 0)
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_default();
        let id = self.id.trim_start_matches("local-");
        format!("{date} [{id}]").trim().to_string()
    }
}

pub const FOLDER: &str = "Earlier versions";

/// The same file: same hash, or (without hashes) same link, or same name
/// and size.
fn same_file(a: &MediaFile, b: &MediaFile) -> bool {
    match (&a.sha256, &b.sha256) {
        (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
        // Links that expire (Pawchive) change between fetches: then the name
        // and (when both known) the size decide.
        _ => {
            a.url == b.url
                || (a.name == b.name && (a.size.is_none() || b.size.is_none() || a.size == b.size))
        }
    }
}

fn passwords_of(p: &Post) -> Vec<String> {
    let names: Vec<String> = p.files.iter().map(|f| f.name.clone()).collect();
    crate::passwords::find(p.html.as_deref(), &p.text, &names)
}

fn norm_text(t: &str) -> String {
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The raw HTML when both have it (a newer text extraction in the app
/// shouldn't look like an edit), else the text.
fn text_differs(html: Option<&str>, text: &str, current: &Post) -> bool {
    match (html, current.html.as_deref()) {
        (Some(a), Some(b)) => norm_text(a) != norm_text(b),
        _ => norm_text(text) != norm_text(&current.text),
    }
}

/// What `old` (an earlier version) has that `current` doesn't, or None when
/// nothing differs. Files on external hosts are left out (they're found
/// through the links).
pub fn diff(current: &Post, old: &Post, id: String, edited: i64, added: i64) -> Option<Revision> {
    let files = old
        .files
        .iter()
        .filter(|f| crate::external::detect(&f.url).is_none())
        .filter(|f| !current.files.iter().any(|c| same_file(c, f)))
        .cloned()
        .collect();
    let now_links = crate::external::post_links(current);
    let links = crate::external::post_links(old)
        .into_iter()
        .filter(|l| !now_links.contains(l))
        .collect();
    let now_pw = passwords_of(current);
    let passwords = passwords_of(old)
        .into_iter()
        .filter(|p| !now_pw.contains(p))
        .collect();
    let text_changed = text_differs(old.html.as_deref(), &old.text, current);
    let r = Revision {
        id,
        edited,
        added,
        title: (old.title.trim() != current.title.trim() && !old.title.trim().is_empty())
            .then(|| old.title.clone()),
        html: text_changed.then(|| old.html.clone()).flatten(),
        text: text_changed.then(|| old.text.clone()),
        files,
        links,
        passwords,
    };
    (!r.is_empty()).then_some(r)
}

/// Combine `older` revisions (from the cache) into the post's own: one entry
/// per id, newest first, anything the current version has (again) dropped,
/// and each file, link and password listed only in the newest version that
/// has it.
pub fn merge(current: &mut Post, older: Vec<Revision>) {
    let mut all = std::mem::take(&mut current.revisions);
    for r in older {
        if !all.iter().any(|x| x.id == r.id) {
            all.push(r);
        }
    }
    all.sort_by_key(|r| std::cmp::Reverse((r.edited.max(r.added), r.added)));
    let now_links = crate::external::post_links(current);
    let now_pw = passwords_of(current);
    let mut seen_files: Vec<MediaFile> = current.files.clone();
    let mut seen_links: HashSet<String> = now_links.into_iter().collect();
    let mut seen_pw: HashSet<String> = now_pw.into_iter().collect();
    for r in all.iter_mut() {
        r.files.retain(|f| {
            let new = !seen_files.iter().any(|s| same_file(s, f));
            if new {
                seen_files.push(f.clone());
            }
            new
        });
        r.links.retain(|l| seen_links.insert(l.clone()));
        r.passwords.retain(|p| seen_pw.insert(p.clone()));
        if r.text
            .as_deref()
            .is_some_and(|t| !text_differs(r.html.as_deref(), t, current))
        {
            r.text = None;
            r.html = None;
        }
        if r.title.as_deref().map(str::trim) == Some(current.title.trim()) {
            r.title = None;
        }
    }
    all.retain(|r| !r.is_empty());
    current.revisions = all;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sites::{MediaKind, SiteId};

    fn file(name: &str, sha: &str) -> MediaFile {
        MediaFile {
            preview_only: false,
            url: format!("https://kemono.cr/data/{sha}.zip"),
            alternates: vec![],
            name: name.into(),
            kind: MediaKind::Other,
            thumb_url: None,
            thumbhash: None,
            sha256: Some(sha.into()),
            md5: None,
            uploaded: None,
            size: None,
            width: None,
            height: None,
            duration_ms: None,
        }
    }

    fn post(text: &str, files: Vec<MediaFile>) -> Post {
        let mut p = crate::paths::tests::post();
        p.site = SiteId::Kemono;
        p.text = text.into();
        p.html = Some(format!("<p>{text}</p>"));
        p.files = files;
        p
    }

    #[test]
    fn only_what_the_old_version_adds_is_kept() {
        let cur = post(
            "New set! https://mega.nz/file/new#k password: two",
            vec![file("a.jpg", "aa"), file("set.zip", "bb")],
        );
        let old = post(
            "New set! https://mega.nz/file/old#k password: one",
            vec![file("a.jpg", "aa"), file("set.zip", "cc")],
        );
        let r = diff(&cur, &old, "7".into(), 1, 2).unwrap();
        assert_eq!(r.files.len(), 1);
        assert_eq!(r.files[0].sha256.as_deref(), Some("cc"));
        assert_eq!(r.links, ["https://mega.nz/file/old#k"]);
        assert_eq!(r.passwords, ["one"]);
        assert!(r.text.is_some());
        assert!(diff(&cur, &cur.clone(), "8".into(), 1, 2).is_none());
    }

    #[test]
    fn merged_versions_list_each_file_once() {
        let mut cur = post("x", vec![file("a.jpg", "aa")]);
        let r1 = diff(
            &cur,
            &post("x", vec![file("b.jpg", "bb")]),
            "1".into(),
            10,
            10,
        )
        .unwrap();
        let r2 = diff(
            &cur,
            &post("x", vec![file("b.jpg", "bb"), file("c.jpg", "cc")]),
            "2".into(),
            20,
            20,
        )
        .unwrap();
        cur.revisions = vec![r1];
        merge(&mut cur, vec![r2]);
        // b.jpg is listed in the newer version only, which leaves the older
        // one with nothing of its own.
        assert_eq!(cur.revisions.len(), 1);
        assert_eq!(cur.revisions[0].id, "2");
        assert_eq!(cur.revisions[0].files.len(), 2);
    }
}
