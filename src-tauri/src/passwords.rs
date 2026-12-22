//! Archive passwords written in a post's text, such as
//! `<strong>Password:</strong> feeltheglamourinpink`.

use std::sync::LazyLock;

use regex::Regex;

/// Words that introduce a password, in the languages creators commonly use.
static LABEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^\p{L}])(?:(?:zip|rar|7z|archive|file|download|unzip|extraction)\s+)?(passwords?|passwort|passcode|passwd|pwd|pw|pass|contraseña|contrasena|senha|mot de passe|пароль|パスワード|解凍パス|パス|密码|密碼|解压码|解壓碼|비밀번호|암호)(?:\s+is)?\s*([:：=]|-|–|—)?\s*(.*)$",
    )
    .unwrap()
});

// Explicit month labels sometimes omit both the colon and the word "is".
static MONTHLY_CODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)^password\s+for\s+this\s+month\b\s*(?:is\b\s*)?(?:[:：=–—-]\s*)?["'“‘]?([0-9]{4,12})["'”’]?[.!]?$"#).unwrap()
});

/// Words that follow "password" in prose rather than a password itself.
const NOT_PASSWORDS: &[&str] = &[
    "is",
    "for",
    "will",
    "in",
    "the",
    "to",
    "below",
    "above",
    "same",
    "on",
    "protected",
    "required",
    "and",
    "or",
    "of",
    "if",
    "you",
    "your",
    "with",
    "here",
    "has",
    "was",
    "are",
    "be",
    "as",
    "at",
    "by",
    "not",
    "no",
    "none",
    "a",
    "an",
    "this",
    "that",
    "it",
    "please",
    "should",
    "can",
    "may",
    "changed",
    "change",
    "reset",
    "free",
    "patrons",
    "tier",
    "post",
    "posted",
    "file",
    "files",
    "zip",
    "rar",
    "archive",
    "protect",
    "locked",
];

/// Plain text with line breaks where the HTML had block breaks.
pub fn html_to_text(html: &str) -> String {
    static BREAK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)<br\s*/?>|</p>|</div>|</li>|</h\d>|</tr>").unwrap());
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
    let s = BREAK.replace_all(html, "\n");
    let s = TAG.replace_all(&s, "");
    s.replace("&nbsp;", " ")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn clean(value: &str) -> Option<String> {
    let v = value
        .trim()
        .trim_matches(|c: char| "\"'`“”‘’「」『』【】[]()<>«»*_".contains(c))
        .trim();
    if v.is_empty() || v.chars().count() > 128 {
        return None;
    }
    let words: Vec<&str> = v.split_whitespace().collect();
    // A sentence after the label: the password is usually its first word only
    // when the rest is commentary ("abc123 (case sensitive)").
    let v = if words.len() > 3 { words[0] } else { v };
    let v = v.trim_matches(|c: char| "\"'`“”‘’「」『』【】[]()<>«»*_,;".contains(c));
    let first = v.split_whitespace().next().unwrap_or("").to_lowercase();
    if v.is_empty() || NOT_PASSWORDS.contains(&first.as_str()) || v.starts_with("http") {
        return None;
    }
    Some(v.to_string())
}

/// Passwords found in a post (HTML preferred, plain text otherwise).
/// Labels a line of several passwords can use: the archive names without
/// their extension ("Main Set" for "Main Set.zip"), and their parts.
fn labels_from(file_names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in file_names {
        if !crate::extract::is_archive(std::path::Path::new(n)) {
            continue;
        }
        let stem = n.rsplit_once('.').map_or(n.as_str(), |(a, _)| a);
        let stem = stem.split(".part").next().unwrap_or(stem);
        let mut cands = vec![stem.to_string(), stem.replace(['_', '-'], " ")];
        cands.extend(stem.split(['_', '-', ' ']).map(str::to_string));
        for c in cands {
            let c = c.trim().to_lowercase();
            if c.len() >= 3 && !out.contains(&c) {
                out.push(c);
            }
        }
    }
    // Longest first, so "main set" wins over "set".
    out.sort_by_key(|l| std::cmp::Reverse(l.len()));
    out
}

/// "Main Set: abcBonus: def" (labels glued to the previous value when the
/// post lost its line breaks) -> ["abc", "def"]. A label is an archive's
/// name, or failing that a capitalised word right before the colon.
fn split_labeled(line: &str, labels: &[String]) -> Vec<String> {
    static TAIL_WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[A-Z][A-Za-z0-9]*(?: [A-Z][A-Za-z0-9]*)*$").unwrap());
    let segs: Vec<&str> = line.split([':', '：']).collect();
    if segs.len() < 2 {
        return vec![];
    }
    let mut out = Vec::new();
    for (i, seg) in segs.iter().enumerate().skip(1) {
        let mut v = seg.trim().to_string();
        if i < segs.len() - 1 {
            // Strip the next value's label off the end.
            let lower = v.to_lowercase();
            let boundary = labels.iter().find_map(|label| {
                if !lower.ends_with(label) || lower.len() <= label.len() {
                    return None;
                }
                let mut lowered_bytes = 0;
                for (i, c) in v.char_indices().rev() {
                    lowered_bytes += c.to_lowercase().map(char::len_utf8).sum::<usize>();
                    if lowered_bytes >= label.len() {
                        return (lowered_bytes == label.len()).then_some(i);
                    }
                }
                None
            });
            if let Some(i) = boundary {
                v.truncate(i);
            } else if let Some(m) = TAIL_WORD.find(&v) {
                if m.start() > 0 {
                    v.truncate(m.start());
                } else {
                    continue;
                }
            } else {
                continue;
            }
        }
        if let Some(p) = clean(&v) {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// "Label: value" with a short label, as in a list of passwords.
fn is_labeled(line: &str) -> bool {
    static L: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^:：]{1,40}[:：]\s+\S").unwrap());
    L.is_match(line)
}

/// Some creators put `use> ...` or `use>> ...` immediately after a protected
/// MEGA link. Keep the link when flattening HTML so ordinary "use>" prose
/// cannot be mistaken for a password. Unlike a loose password label, this
/// explicit marker can preserve punctuation on either end of the value.
fn mega_use_passwords(html: Option<&str>, text: &str) -> Vec<String> {
    // Leave the ordinary posts on the existing parser path.
    let html = html.filter(|h| h.contains("#P!"));
    if html.is_none() && !text.contains("#P!") {
        return Vec::new();
    }
    static ANCHOR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<a\b[^>]*?\s+href\s*=\s*["'](https?://(?:www\.)?mega\.(?:nz|co\.nz|io)/#P![A-Za-z0-9_/-]+)["'][^>]*>.*?</a\s*>"#).unwrap()
    });
    static USE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:^|[\s(<])(https?://(?:www\.)?mega\.(?:nz|co\.nz|io)/#P![A-Za-z0-9_-]+(?:/file/[A-Za-z0-9_-]+)?)(?:[ \t]+(?:"[^"\r\n]*"|'[^'\r\n]*'))?[)>]?(?:\*\*|__)?[ \t]*use>+[ \t]*([^\s]+)"#).unwrap()
    });
    let mut out = Vec::new();
    let html_text = html.map(|h| html_to_text(&ANCHOR.replace_all(h, " $1 ")));
    for body in html_text.as_deref().into_iter().chain(std::iter::once(text)) {
        for line in body.lines() {
            let line = line.trim();
            for c in USE.captures_iter(line) {
                if !crate::external::canonical(&c[1])
                    .is_some_and(|url| crate::external::mega_is_protected(&url))
                {
                    continue;
                }
                let captured = c.get(2).unwrap();
                let mut value = captured.as_str();
                // Markdown headings may wrap the whole line in emphasis.
                // Remove that closing delimiter, not arbitrary punctuation.
                let start = line.trim_start_matches('#').trim_start();
                for mark in ["**", "__"] {
                    if start.starts_with(mark) && captured.end() == line.len() {
                        value = value.strip_suffix(mark).unwrap_or(value);
                        break;
                    }
                }
                if !value.is_empty() && value.chars().count() <= 128 && !out.iter().any(|p| p == value) {
                    out.push(value.to_string());
                }
            }
        }
    }
    out
}

/// Passwords in a post's text. `file_names` (the post's files) help to
/// split a line like "Main Set: abcBonus: def" that names the archives.
pub fn find(html: Option<&str>, text: &str, file_names: &[String]) -> Vec<String> {
    let labels = labels_from(file_names);
    let body = match html {
        Some(h) if !h.trim().is_empty() => html_to_text(h),
        _ => text.to_string(),
    };
    let lines: Vec<&str> = body.lines().map(str::trim).collect();
    let mut out = mega_use_passwords(html, text);
    for (i, line) in lines.iter().enumerate() {
        if let Some(c) = MONTHLY_CODE.captures(line) {
            let code = c[1].to_string();
            if !out.contains(&code) {
                out.push(code);
            }
            continue;
        }
        let Some(c) = LABEL.captures(line) else {
            continue;
        };
        let label = c[1].to_lowercase();
        let has_sep = c.get(2).is_some();
        // Short labels ("pass", "pw") only count with a separator, so that
        // "pass the time" isn't read as a password.
        if matches!(label.as_str(), "pass" | "pw" | "pwd" | "passwd" | "パス") && !has_sep {
            continue;
        }
        let rest = c[3].trim();
        // Several passwords, one per archive: "Main: abc" lines after the
        // label, or "Main: abc Bonus: def" after it on the same line.
        let listed: Vec<&str> = if rest.is_empty() && has_sep {
            lines[i + 1..]
                .iter()
                .filter(|l| !l.is_empty())
                .take(8)
                .take_while(|l| is_labeled(l))
                .copied()
                .collect()
        } else if is_labeled(rest) {
            vec![rest]
        } else {
            vec![]
        };
        let mut found_listed = false;
        for l in listed {
            for p in split_labeled(l, &labels) {
                found_listed = true;
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        if found_listed {
            continue;
        }
        let value = if rest.is_empty() && has_sep {
            // "Password:" on its own line, the password on the next one.
            lines[i + 1..]
                .iter()
                .find(|l| !l.is_empty())
                .copied()
                .unwrap_or("")
        } else if has_sep || line.to_lowercase().contains(" is ") {
            rest
        } else {
            ""
        };
        if let Some(p) = clean(value) {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_passwords() {
        let html = "<p>And here it is!</p><p><strong>Password:</strong> feeltheglamourinpink</p><p>I create all my zip files with 7zip. So if you get an error and it won't open, install 7zip and unzip it through that.</p>";
        assert_eq!(find(Some(html), "", &[]), vec!["feeltheglamourinpink"]);
        assert_eq!(find(None, "Password is: hunter2", &[]), vec!["hunter2"]);
        assert_eq!(find(None, "The password is Abc-123", &[]), vec!["Abc-123"]);
        assert_eq!(find(None, "pw: x9y8\nPW: x9y8", &[]), vec!["x9y8"]);
        assert_eq!(
            find(None, "Password:\n\n  \"s3cret!\"", &[]),
            vec!["s3cret!"]
        );
        assert_eq!(find(None, "パスワード：ねこ123", &[]), vec!["ねこ123"]);
        assert_eq!(
            find(
                None,
                "ZIP password - lewd2024 (case sensitive, enjoy everyone!)",
                &[]
            ),
            vec!["lewd2024"]
        );
        assert_eq!(
            find(None, "RAR Password = 【secretkey】", &[]),
            vec!["secretkey"]
        );
    }

    #[test]
    fn numeric_monthly_password_without_separator() {
        assert_eq!(find(None, "Password for this month 0427", &[]), vec!["0427"]);
        assert_eq!(
            find(Some("<p><strong>Password for this month</strong> is: 0427.</p>"), "", &[]),
            vec!["0427"]
        );
        assert!(find(None, "Password for this month will be sent on 0427", &[]).is_empty());
    }

    #[test]
    fn protected_mega_link_use_markers_preserve_password_punctuation() {
        // Shape-valid, synthetic protected URL; no external lookup is needed.
        let link = format!("https://mega.nz/#P!{}", "A".repeat(118));
        let markdown = format!(r#"# **[DOWNLOAD]({link} "{link}") use>> Qw-@+=07)zL**"#);
        assert_eq!(find(None, &markdown, &[]), ["Qw-@+=07)zL"]);
        let markdown = format!("[DOWNLOAD]({link}) use> Ab-+07).\nPassword: ordinary");
        assert_eq!(find(None, &markdown, &[]), ["Ab-+07).", "ordinary"]);
        let html = format!(r#"<h1><strong><a href="{link}">DOWNLOAD</a> use&gt;&gt; Qw-@+=07)zL</strong></h1>"#);
        assert_eq!(find(Some(&html), "DOWNLOAD use>> Qw-@+=07)zL", &[]), ["Qw-@+=07)zL"]);
        let html = format!(r#"<p><a href='{link}' title='download'>Download</a> use&gt; Ab&amp;07).</p>"#);
        assert_eq!(find(Some(&html), "", &[]), ["Ab&07)."]);
        assert!(find(None, "Please use>> ordinary", &[]).is_empty());
        assert!(find(None, "https://mega.nz/file/abcd1234#test use>> ordinary", &[]).is_empty());
        assert!(find(None, "https://mega.nz/#P!invalid use>> ordinary", &[]).is_empty());
        assert!(find(None, &format!("{link}\nPlease use>> ordinary"), &[]).is_empty());
        assert!(find(None, &format!("{link} is an example; use>> ordinary"), &[]).is_empty());
    }

    #[test]
    fn labels_with_case_expansion_do_not_split_the_previous_password() {
        assert_eq!(
            split_labeled("Set: caféİmage: secret", &["i\u{307}mage".into()]),
            ["café", "secret"]
        );
    }

    #[test]
    fn several_passwords_one_per_archive() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Line break lost on the site: the labels are the zips' names.
        let html = "<p><strong>Passwords:</strong></p><p>Main Set: simplythebreastBonus: breasterthanalltherest</p>";
        assert_eq!(
            find(
                Some(html),
                "",
                &names(&["Main Set.zip", "Bonus.zip", "a.jpg"])
            ),
            vec!["simplythebreast", "breasterthanalltherest"]
        );
        // The same without the file names: a capitalised word before a colon.
        assert_eq!(
            find(Some(html), "", &[]),
            vec!["simplythebreast", "breasterthanalltherest"]
        );
        assert_eq!(
            find(None, "Passwords:\nMain: abc123\nBonus: def456\nEnjoy!", &[]),
            vec!["abc123", "def456"]
        );
        assert_eq!(
            find(None, "Passwords: bouncebouncebounce", &[]),
            vec!["bouncebouncebounce"]
        );
        assert_eq!(
            find(
                None,
                "Password: TPATB3_Bonus: xyz",
                &names(&["TPATB3_Bonus.zip"])
            ),
            vec!["xyz"]
        );
    }

    #[test]
    fn ignores_prose() {
        assert!(find(None, "Password will be posted on Discord", &[]).is_empty());
        assert!(find(None, "I'll pass the time drawing", &[]).is_empty());
        assert!(find(None, "The password for patrons is in the next post", &[]).is_empty());
        assert!(find(None, "Compass: north", &[]).is_empty());
        assert!(find(None, "No password this time", &[]).is_empty());
        assert!(find(None, "Password: https://example.com/howto", &[]).is_empty());
    }
}
