//! Turns the user's folder/file templates into safe, cross-platform paths.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::settings::Settings;
use crate::sites::{MediaFile, Post};

const MAX_COMPONENT: usize = 150;
// Leave space below the common 255-byte filesystem limit for suffixes (.part).
const MAX_COMPONENT_BYTES: usize = 240;

fn truncate_bytes(value: &mut String, bytes: usize) {
    let mut end = bytes.min(value.len());
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
}

/// Make a string safe as a single path component on Windows, macOS and Linux.
pub fn sanitize(input: &str) -> String {
    let mut out: String = input
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().count() > MAX_COMPONENT {
        out = out.chars().take(MAX_COMPONENT).collect();
    }
    truncate_bytes(&mut out, MAX_COMPONENT_BYTES - 1); // reserve the leading underscore for device names
    let out = out.trim().trim_end_matches(['.', ' ']).to_string();
    let upper = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.as_bytes()[3].is_ascii_digit());
    if out.is_empty() || out == "." || out == ".." {
        "_".to_string()
    } else if reserved {
        format!("_{out}")
    } else {
        out
    }
}

/// Fill `{key}` placeholders. Values are sanitized individually; `/` in the
/// template itself separates folders. Unknown placeholders are left out.
pub fn render(template: &str, vars: &HashMap<&str, String>) -> Vec<String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        match rest[start..].find('}') {
            Some(end) => {
                let key = &rest[start + 1..start + end];
                if let Some(v) = vars.get(key) {
                    out.push_str(&sanitize(v).replace('/', "_"));
                }
                rest = &rest[start + end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out.split(['/', '\\'])
        .map(sanitize)
        .filter(|c| c != "_" || out.trim().is_empty())
        .collect()
}

pub fn post_title(post: &Post) -> String {
    let base = post_title_inner(post);
    // DMs are marked so they're easy to tell apart in folders and lists.
    if crate::sites::is_dm_id(&post.id) && base != post.id {
        format!("DM - {base}")
    } else {
        base
    }
}

fn post_title_inner(post: &Post) -> String {
    let t = post.title.trim();
    if !t.is_empty() {
        return t.chars().take(100).collect();
    }
    let first = post
        .text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if first.is_empty() {
        post.id.clone()
    } else {
        first.chars().take(60).collect()
    }
}

/// `{date}`, `{year}`, `{month}` of folder and file names: always
/// YYYY-MM-DD (UTC), whatever date format the app shows dates in, so folders
/// sort by date and never move when that setting changes.
fn date_parts(ts: i64) -> (String, String, String) {
    match chrono::DateTime::from_timestamp(ts, 0).filter(|_| ts > 0) {
        Some(d) => (
            d.format("%Y-%m-%d").to_string(),
            d.format("%Y").to_string(),
            d.format("%m").to_string(),
        ),
        None => ("undated".into(), "undated".into(), "00".into()),
    }
}

/// The creator's folder (the rendered creator template under the root).
pub fn creator_dir(
    s: &Settings,
    site: &str,
    service: &str,
    creator_id: &str,
    creator_name: &str,
) -> PathBuf {
    let mut vars: HashMap<&str, String> = HashMap::new();
    vars.insert("site", site.to_string());
    vars.insert("service", service.to_string());
    vars.insert(
        "creator",
        if creator_name.is_empty() {
            creator_id.to_string()
        } else {
            creator_name.to_string()
        },
    );
    vars.insert("creator_id", creator_id.to_string());
    let mut dir = PathBuf::from(&s.download_root);
    for c in render(&s.creator_template, &vars) {
        dir.push(c);
    }
    dir
}

pub struct PostPaths {
    pub post_dir: PathBuf,
    /// Where post.json goes.
    pub metadata: PathBuf,
    /// The creator's folder (the post folder's parent, or the same folder
    /// when posts aren't given folders of their own).
    pub creator_dir: PathBuf,
}

pub fn post_paths(s: &Settings, post: &Post, creator_name: &str) -> PostPaths {
    let (date, year, month) = date_parts(post.published);
    let mut vars: HashMap<&str, String> = HashMap::new();
    vars.insert("site", post.site.as_str().to_string());
    vars.insert("service", post.service.clone());
    vars.insert(
        "creator",
        if creator_name.is_empty() {
            post.creator_id.clone()
        } else {
            creator_name.to_string()
        },
    );
    vars.insert("creator_id", post.creator_id.clone());
    vars.insert("post_id", post.id.clone());
    vars.insert("title", post_title(post));
    vars.insert("date", date);
    vars.insert("year", year);
    vars.insert("month", month);

    let mut dir = PathBuf::from(&s.download_root);
    for c in render(&s.creator_template, &vars) {
        dir.push(c);
    }
    let creator_dir = dir.clone();
    let post_parts = render(&s.post_template, &vars);
    let flat = post_parts.is_empty() || s.post_template.trim().is_empty();
    for c in &post_parts {
        dir.push(c);
    }
    let metadata = if flat {
        dir.join(format!("{}.json", sanitize(&post.id)))
    } else {
        dir.join("post.json")
    };
    PostPaths {
        post_dir: dir,
        metadata,
        creator_dir,
    }
}

pub fn file_name(
    s: &Settings,
    post: &Post,
    file: &MediaFile,
    index: usize,
    count: usize,
) -> String {
    // The older .z01 + .zip layout shares a name too, but its central
    // directory refers to separate disk offsets; do not treat as byte slices.
    let spanned = crate::extract::spanned_zip_part(&file.name).or_else(|| {
        let stem = crate::extract::spanned_zip_stem(&file.name)?;
        post.files.iter().any(|f| crate::extract::spanned_zip_part(&f.name)
            .is_some_and(|(base, _)| base.eq_ignore_ascii_case(stem))).then_some((stem, 0))
    });
    if let Some((stem, part)) = spanned {
        let first = post.files.iter().position(|f| crate::extract::spanned_zip_part(&f.name)
            .is_some_and(|(base, _)| base.eq_ignore_ascii_case(stem))).unwrap_or(index);
        let width = count.to_string().len().max(2);
        let mut base = format!("{:0width$} {}", first + 1, sanitize(stem));
        if s.post_template.trim().is_empty() { base = format!("{} {base}", sanitize(&post.id)); }
        let suffix = if part == 0 { ".zip".into() } else { format!(".z{part:02}") };
        truncate_bytes(&mut base, MAX_COMPONENT_BYTES - suffix.len());
        return format!("{base}{suffix}");
    }
    if let Some((stem, ext, part)) = crate::extract::split_part(&file.name) {
        // Every volume must have the same prefix, even when a file template
        // contains the per-file index or hash. Keep the original archive stem
        // and a single index from the first listed volume of this set.
        let first = post.files.iter().position(|f| crate::extract::split_part(&f.name)
            .is_some_and(|(base, format, _)| format == ext && base.eq_ignore_ascii_case(stem))).unwrap_or(index);
        let width = count.to_string().len().max(2);
        let mut base = if s.file_template.is_empty() || s.file_template.contains("{index}") {
            format!("{:0width$} {}", first + 1, sanitize(stem))
        } else { sanitize(stem) };
        if s.post_template.trim().is_empty() {
            base = format!("{} {base}", sanitize(&post.id));
        }
        let suffix = crate::extract::volume_name("", ext, part);
        truncate_bytes(&mut base, MAX_COMPONENT_BYTES - suffix.len());
        return format!("{}{suffix}", base.trim_end_matches(['.', ' ']));
    }
    let (date, _, _) = date_parts(post.published);
    let (stem, ext) = match file.name.rsplit_once('.') {
        Some((st, ex)) if !st.is_empty()
            && (1..=8).contains(&ex.len()) && ex.bytes().all(|b| b.is_ascii_alphanumeric()) =>
            (st.to_string(), ex.to_string()),
        _ => (file.name.clone(), String::new()),
    };
    let width = count.to_string().len().max(2);
    let mut vars: HashMap<&str, String> = HashMap::new();
    vars.insert("index", format!("{:0width$}", index + 1));
    vars.insert("filename", file.name.clone());
    vars.insert("stem", stem);
    vars.insert("ext", ext.clone());
    vars.insert("post_id", post.id.clone());
    vars.insert("title", post_title(post));
    vars.insert("date", date);
    vars.insert("hash", file.sha256.clone().unwrap_or_default());
    let template = if s.file_template.trim().is_empty() {
        "{index} {filename}"
    } else {
        &s.file_template
    };
    let mut name = render(template, &vars).join("_");
    if name.trim_matches(['_', ' ', '.']).is_empty() {
        name = sanitize(&file.name);
    }
    if !ext.is_empty() {
        let suffix = format!(".{ext}");
        if name.to_ascii_lowercase().ends_with(&suffix.to_ascii_lowercase()) {
            name.truncate(name.len() - suffix.len());
        }
        truncate_bytes(&mut name, MAX_COMPONENT_BYTES - suffix.len());
        name = name.trim_end_matches(['.', ' ']).to_owned();
        if name.is_empty() {
            name.push('_');
        }
        name.push_str(&suffix);
    } else {
        truncate_bytes(&mut name, MAX_COMPONENT_BYTES);
        name = name.trim_end_matches(['.', ' ']).to_owned();
    }
    name
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::sites::{MediaKind, SiteId};

    pub(crate) fn post() -> Post {
        Post {
            site: SiteId::Kemono,
            service: "patreon".into(),
            creator_id: "123".into(),
            creator_name: None,
            id: "999".into(),
            title: "Hello: World / Part?".into(),
            text: String::new(),
            html: None,
            published: 1767806452,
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
    fn sanitizes() {
        assert_eq!(sanitize("a/b\\c:d"), "a_b_c_d");
        assert_eq!(sanitize("CON"), "_CON");
        assert_eq!(sanitize("  trailing.  "), "trailing");
        assert_eq!(sanitize(""), "_");
        assert!(sanitize(&"あ".repeat(200)).len() <= MAX_COMPONENT_BYTES);
    }

    #[test]
    fn builds_paths() {
        let s = Settings {
            download_root: "/dl".into(),
            ..Default::default()
        };
        let p = post_paths(&s, &post(), "Some Artist");
        assert_eq!(
            p.post_dir,
            PathBuf::from("/dl/patreon/Some Artist/2026-01-07 Hello_ World _ Part_ [999]")
        );
        let f = MediaFile {
            preview_only: false,
            alternates: vec![],
            url: String::new(),
            name: "image.PNG".into(),
            kind: MediaKind::Image,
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
        assert_eq!(file_name(&s, &post(), &f, 0, 3), "01 image.PNG");
        let mut pp = post();
        for ext in ["rar", "zip", "7z"] {
            let mut first = f.clone();
            first.name = crate::extract::volume_name("03 MARCH", ext, 1);
            let mut second = f.clone();
            second.name = crate::extract::volume_name("03 MARCH", ext, 2);
            pp.files = vec![first.clone(), second.clone()];
            assert_eq!(file_name(&s, &pp, &first, 0, 2), format!("01 {}", first.name));
            assert_eq!(file_name(&s, &pp, &second, 1, 2), format!("01 {}", second.name));
        }
        let mut unusual = f.clone();
        unusual.name = format!("{}.PNG", "あ".repeat(200));
        let name = file_name(&s, &post(), &unusual, 0, 3);
        assert!(name.len() <= MAX_COMPONENT_BYTES && name.ends_with(".PNG"));
        unusual.name = "image.jpg?x".into();
        assert!(!file_name(&s, &post(), &unusual, 0, 3).contains('?'));
        unusual.name = "image.jp/g".into();
        assert!(!file_name(&s, &post(), &unusual, 0, 3).contains('/'));
        let s2 = Settings {
            file_template: "{hash}".into(),
            ..s
        };
        assert_eq!(file_name(&s2, &post(), &f, 0, 3), "image.PNG");
    }
}

#[cfg(test)]
mod date_tests {
    #[test]
    fn folder_dates_are_always_iso() {
        // 2025-12-06 10:00 UTC
        assert_eq!(
            super::date_parts(1_765_015_200),
            ("2025-12-06".to_string(), "2025".to_string(), "12".to_string())
        );
        assert_eq!(super::date_parts(0).0, "undated");
    }
}
