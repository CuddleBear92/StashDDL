//! Archive passwords written in a post's text, such as
//! `<strong>Password:</strong> feeltheglamourinpink`.

use std::sync::LazyLock;

use regex::Regex;

/// Words that introduce a password, in the languages creators commonly use.
static LABEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^\p{L}])(?:(?:zip|rar|7z|archive|file|download|unzip|extraction)\s+)?(password|passwort|passcode|passwd|pwd|pw|pass|contraseña|contrasena|senha|mot de passe|пароль|パスワード|解凍パス|パス|密码|密碼|解压码|解壓碼|비밀번호|암호)(?:\s+is)?\s*([:：=]|-|–|—)?\s*(.*)$",
    )
    .unwrap()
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
pub fn find(html: Option<&str>, text: &str) -> Vec<String> {
    let body = match html {
        Some(h) if !h.trim().is_empty() => html_to_text(h),
        _ => text.to_string(),
    };
    let lines: Vec<&str> = body.lines().map(str::trim).collect();
    let mut out: Vec<String> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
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
        assert_eq!(find(Some(html), ""), vec!["feeltheglamourinpink"]);
        assert_eq!(find(None, "Password is: hunter2"), vec!["hunter2"]);
        assert_eq!(find(None, "The password is Abc-123"), vec!["Abc-123"]);
        assert_eq!(find(None, "pw: x9y8\nPW: x9y8"), vec!["x9y8"]);
        assert_eq!(find(None, "Password:\n\n  \"s3cret!\""), vec!["s3cret!"]);
        assert_eq!(find(None, "パスワード：ねこ123"), vec!["ねこ123"]);
        assert_eq!(
            find(
                None,
                "ZIP password - lewd2024 (case sensitive, enjoy everyone!)"
            ),
            vec!["lewd2024"]
        );
        assert_eq!(
            find(None, "RAR Password = 【secretkey】"),
            vec!["secretkey"]
        );
    }

    #[test]
    fn ignores_prose() {
        assert!(find(None, "Password will be posted on Discord").is_empty());
        assert!(find(None, "I'll pass the time drawing").is_empty());
        assert!(find(None, "The password for patrons is in the next post").is_empty());
        assert!(find(None, "Compass: north").is_empty());
        assert!(find(None, "No password this time").is_empty());
        assert!(find(None, "Password: https://example.com/howto").is_empty());
    }
}
