//! Public Filen v2 shares. Metadata and file chunks are authenticated before use.
use crate::error::{Error, Result};
use aes_gcm::{aead::Aead, Aes256Gcm, KeyInit, Nonce};
use base64::{engine::general_purpose::STANDARD, Engine};
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2_legacy::Sha512;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use url::Url;

pub const CHUNK_BYTES: usize = 1 << 20;
type Parsed<T> = std::result::Result<T, &'static str>;
const WEB: &str = "https://app.filen.io/#/";
const GATEWAY: &str = "https://gateway.filen.io/v3";
const EGRESS: &str = "https://egest.filen.io";
#[derive(PartialEq, Eq)]
enum Kind {
    File,
    Folder,
}
struct Link {
    kind: Kind,
    uuid: String,
    key: Vec<u8>,
}

fn uuid(x: &str) -> bool {
    x.len() == 36
        && x.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}
fn parse(raw: &str) -> Parsed<Link> {
    let u = Url::parse(raw.trim()).map_err(|_| "invalid link")?;
    if u.scheme() != "https"
        || !matches!(
            u.host_str(),
            Some("app.filen.io" | "drive.filen.io" | "filen.io")
        )
        || !u.username().is_empty()
        || u.password().is_some()
        || u.port().is_some()
    {
        return Err("unsupported Filen link host");
    }
    let frag = percent_decode_str(u.fragment().ok_or("missing share key")?)
        .decode_utf8()
        .map_err(|_| "invalid link fragment")?;
    let routed = frag.starts_with('/');
    let (route, key) = if routed {
        frag.split_once('#').ok_or("missing share key")?
    } else {
        (u.path(), &*frag)
    };
    let (letter, id) = route
        .trim_matches('/')
        .split_once('/')
        .ok_or("invalid share path")?;
    if !uuid(id) || key.is_empty() || key.len() > 128 {
        return Err("invalid share ID or key");
    }
    let decoded = hex::decode(key)
        .ok()
        .filter(|k| k.len() == 32 && k.iter().all(|&n| (b'!'..=b'~').contains(&n)));
    // Classic paths and modern hash-router paths do not swap d/f. Current
    // hex-key path-style links use the opposite letters.
    let swap = !routed && decoded.is_some();
    let kind = match (letter, swap) {
        ("f", false) | ("d", true) => Kind::Folder,
        ("d", false) | ("f", true) => Kind::File,
        _ => return Err("unknown Filen share type"),
    };
    let key = decoded.unwrap_or_else(|| key.as_bytes().to_vec());
    if key.len() != 32 || !key.iter().all(|&b| (b'!'..=b'~').contains(&b)) {
        return Err("unsupported share key");
    }
    Ok(Link {
        kind,
        uuid: id.to_ascii_lowercase(),
        key,
    })
}

fn decrypt(key: &[u8], nonce: &[u8], data: &[u8]) -> Parsed<Vec<u8>> {
    if nonce.len() != 12 || data.len() < 16 {
        return Err("invalid encrypted record");
    }
    Aes256Gcm::new_from_slice(key)
        .map_err(|_| "invalid decryption key")?
        .decrypt(Nonce::from_slice(nonce), data)
        .map_err(|_| "record authentication failed")
}
fn metadata(value: &str, key: &[u8]) -> Parsed<Vec<u8>> {
    let bytes = value.as_bytes();
    if bytes.len() < 15 || !bytes.starts_with(b"002") {
        return Err("unsupported metadata version");
    }
    let mut derived = [0; 32];
    pbkdf2::pbkdf2_hmac::<Sha512>(key, key, 1, &mut derived);
    let body = STANDARD
        .decode(&bytes[15..])
        .map_err(|_| "invalid metadata encoding")?;
    decrypt(&derived, &bytes[3..15], &body)
}
fn safe_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|x| x.is_control() || "/\\:<>|?*\"".contains(x))
        && !matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.as_bytes()[3].is_ascii_digit())
}

#[derive(Deserialize)]
struct FileFields {
    name: String,
    size: u64,
    key: String,
}
#[derive(Deserialize)]
struct Node {
    uuid: String,
    bucket: String,
    region: String,
    chunks: u32,
    version: u8,
}
#[derive(Deserialize)]
struct Listed {
    #[serde(flatten)]
    node: Node,
    metadata: String,
}
#[derive(Deserialize)]
struct LinkedFile {
    #[serde(flatten)]
    node: Node,
    name: String,
    size: String,
    #[serde(rename = "downloadBtn")]
    download_btn: Option<Value>,
}
#[derive(Deserialize)]
struct DirInfo {
    parent: String,
    metadata: String,
    #[serde(rename = "hasPassword")]
    has_password: bool,
    #[serde(rename = "downloadBtn")]
    download_btn: Option<Value>,
}
#[derive(Deserialize)]
struct Tree {
    files: Vec<Listed>,
}
#[derive(Deserialize)]
struct Api {
    status: bool,
    data: Option<Value>,
}
pub struct File {
    node: Node,
    fields: FileFields,
}
fn downloads_off(v: Option<&Value>) -> bool {
    v.is_some_and(|v| {
        matches!(v, Value::Bool(false))
            || v.as_i64() == Some(0)
            || matches!(v.as_str(), Some("0" | "false"))
    })
}
fn parse_file(node: Node, fields: FileFields) -> Parsed<File> {
    if node.version != 2 || fields.key.as_bytes().len() != 32 {
        return Err("unsupported chunk version");
    }
    if !uuid(&node.uuid)
        || !safe_name(&fields.name)
        || [&node.region, &node.bucket].into_iter().any(|x| {
            x.is_empty()
                || !x
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
        })
    {
        return Err("invalid file metadata");
    }
    if fields.size.div_ceil(CHUNK_BYTES as u64) != u64::from(node.chunks) {
        return Err("chunk count disagrees with file size");
    }
    Ok(File { node, fields })
}

impl Kind {
    fn route(&self) -> &'static str {
        match self {
            Self::File => "d",
            Self::Folder => "f",
        }
    }
}

pub fn canonical(raw: &str) -> Option<String> {
    let link = parse(raw).ok()?;
    Some(format!(
        "{WEB}{}/{}%23{}",
        link.kind.route(),
        link.uuid,
        hex::encode(link.key)
    ))
}

/// Cache key prefix for a queued file, and the selected file's UUID.
pub fn selection(url: &str) -> Option<(String, &str)> {
    let (share, child) = url.strip_prefix(WEB)?.split_once("/file/")?;
    let (kind, id) = share.split_once('/')?;
    if !matches!(kind, "d" | "f") || !uuid(id) || !uuid(child) {
        return None;
    }
    Some((format!("{WEB}{share}%23"), child))
}

pub fn log_label(link: &str) -> &str {
    if crate::external::detect(link) == Some(crate::external::Host::Filen) {
        "Filen share"
    } else {
        link
    }
}

pub fn client(http: &crate::http::Http) -> Result<reqwest::Client> {
    Ok(http
        .builder()?
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(25))
        .build()?)
}

async fn body(mut resp: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    let status = resp.status();
    if status.as_u16() == 429 {
        let delay = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or(60);
        return Err(Error::source_limit(
            Some(delay),
            "Filen asked The Argonaut to slow down",
        ));
    }
    if !status.is_success() {
        return Err(match status.as_u16() {
            404 | 410 => Error::NotFound,
            500..=599 => Error::Unreachable("Filen is temporarily unavailable".into()),
            _ => Error::other(format!("Filen returned HTTP {status}")),
        });
    }
    let mut out = Vec::new();
    while let Some(b) = resp
        .chunk()
        .await
        .map_err(|_| Error::Unreachable("Filen response interrupted".into()))?
    {
        if b.len() > max - out.len() {
            return Err(Error::other("Filen response exceeded its expected size"));
        }
        out.extend_from_slice(&b);
    }
    Ok(out)
}

async fn query<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    path: &str,
    request: Value,
) -> Result<T> {
    let response = client
        .post(format!("{GATEWAY}{path}"))
        .json(&request)
        .send()
        .await
        .map_err(|_| Error::Unreachable("Filen gateway unreachable".into()))?;
    let result: Api = serde_json::from_slice(&body(response, 16 * 1024 * 1024).await?)
        .map_err(|_| Error::other("invalid Filen gateway response"))?;
    if !result.status {
        return Err(Error::other(
            "Filen declined the request. The share may be unavailable or password-protected.",
        ));
    }
    serde_json::from_value(
        result
            .data
            .ok_or_else(|| Error::other("missing Filen metadata"))?,
    )
    .map_err(|_| Error::other("unsupported Filen response format"))
}

async fn files(client: &reqwest::Client, link: &Link) -> Result<Vec<File>> {
    let invalid = |err| Error::other(format!("Filen: {err}"));
    match link.kind {
        Kind::File => {
            let info: LinkedFile = query(
                client,
                "/file/link/info",
                json!({"uuid":link.uuid,"password":"empty"}),
            )
            .await?;
            if downloads_off(info.download_btn.as_ref()) {
                return Err(Error::other("downloads disabled by the Filen share owner"));
            }
            let name = String::from_utf8(metadata(&info.name, &link.key).map_err(invalid)?)
                .map_err(|_| invalid("invalid file name"))?;
            let size = String::from_utf8(metadata(&info.size, &link.key).map_err(invalid)?)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| invalid("invalid file size"))?;
            let key =
                String::from_utf8(link.key.clone()).map_err(|_| invalid("invalid file key"))?;
            Ok(vec![
                parse_file(info.node, FileFields { name, size, key }).map_err(invalid)?
            ])
        }
        Kind::Folder => {
            let info: DirInfo = query(client, "/dir/link/info", json!({"uuid":link.uuid})).await?;
            if info.has_password {
                return Err(Error::other(
                    "This Filen share has a password; open it in Filen.",
                ));
            }
            if downloads_off(info.download_btn.as_ref()) {
                return Err(Error::other("downloads disabled by the Filen share owner"));
            }
            metadata(&info.metadata, &link.key).map_err(invalid)?;
            if !uuid(&info.parent) {
                return Err(invalid("invalid root folder"));
            }
            let tree: Tree = query(
                client,
                "/dir/download/link",
                json!({"uuid":link.uuid,"parent":info.parent,"password":"empty","skipCache":false}),
            )
            .await?;
            tree.files
                .into_iter()
                .map(|row| {
                    let plain = metadata(&row.metadata, &link.key).map_err(invalid)?;
                    let fields = serde_json::from_slice(&plain)
                        .map_err(|_| invalid("invalid file metadata"))?;
                    parse_file(row.node, fields).map_err(invalid)
                })
                .collect()
        }
    }
}

pub async fn list(http: &crate::http::Http, raw: &str) -> Result<Vec<crate::external::ExtFile>> {
    let link = parse(raw).map_err(Error::other)?;
    let client = client(http)?;
    Ok(files(&client, &link)
        .await?
        .into_iter()
        .map(|f| crate::external::ExtFile {
            url: format!(
                "{WEB}{}/{}/file/{}",
                link.kind.route(),
                link.uuid,
                f.node.uuid
            ),
            name: f.fields.name,
            size: i64::try_from(f.fields.size).ok(),
            host: crate::external::Host::Filen,
            sha256: None,
            md5: None,
            uploaded: None,
        })
        .collect())
}

pub async fn selected(client: &reqwest::Client, raw: &str, child: &str) -> Result<File> {
    let link = parse(raw).map_err(Error::other)?;
    files(client, &link)
        .await?
        .into_iter()
        .find(|f| f.node.uuid.eq_ignore_ascii_case(child))
        .ok_or(Error::NotFound)
}

impl File {
    pub fn size(&self) -> u64 {
        self.fields.size
    }
    pub fn chunks(&self) -> u32 {
        self.node.chunks
    }
    pub async fn chunk_retry(
        &self,
        client: &reqwest::Client,
        index: u32,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>> {
        self.retry_at(client, EGRESS, index, cancel).await
    }

    async fn retry_at(
        &self,
        client: &reqwest::Client,
        base: &str,
        index: u32,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>> {
        for attempt in 0.. {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::other("cancelled"));
            }
            match self.chunk_at(client, base, index).await {
                Err(Error::Unreachable(_)) if attempt < 2 => {
                    tokio::time::sleep(Duration::from_secs(1 + attempt)).await;
                }
                result => return result,
            }
        }
        unreachable!()
    }

    async fn chunk_at(&self, client: &reqwest::Client, base: &str, index: u32) -> Result<Vec<u8>> {
        if index >= self.chunks() {
            return Err(Error::other("Filen chunk out of bounds"));
        }
        let n = &self.node;
        let expected =
            (self.size() - u64::from(index) * CHUNK_BYTES as u64).min(CHUNK_BYTES as u64) as usize;
        let resp = client
            .get(format!(
                "{base}/{}/{}/{}/{index}",
                n.region, n.bucket, n.uuid
            ))
            .send()
            .await
            .map_err(|_| Error::Unreachable("Filen chunk request failed".into()))?;
        let bytes = body(resp, expected + 28).await?;
        if bytes.len() != expected + 28 {
            return Err(Error::Unreachable("Filen chunk was truncated".into()));
        }
        decrypt(self.fields.key.as_bytes(), &bytes[..12], &bytes[12..])
            .map_err(|_| Error::other("Filen chunk authentication failed"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "00000000-0000-0000-0000-000000000001";
    const KEY: &str = "0123456789abcdefghijklmnopqrstuv";

    #[test]
    fn extracts_current_and_legacy_links_and_keeps_key_out_of_file_identity() {
        let hex = hex::encode(KEY);
        let canonical_link = format!("{WEB}f/{ID}%23{hex}");
        for raw in [
            canonical_link.clone(),
            format!("https://drive.filen.io/f/{ID}#{KEY}"),
            format!("https://drive.filen.io/d/{ID}#{hex}"),
        ] {
            assert_eq!(canonical(&raw), Some(canonical_link.clone()));
        }
        assert!(canonical(&format!("https://filen.io.invalid/f/{ID}#{KEY}")).is_none());
        let selected = format!("{WEB}f/{ID}/file/{ID}");
        assert!(canonical(&selected).is_none());
        let (start, child) = selection(&selected).unwrap();
        assert!(canonical_link.starts_with(&start));
        assert_eq!(child, ID);
        assert!(!selected.contains(&hex));
        for n in ["", "..", "x/y", "x\\y", "C:pw", "clip.mp4 ", "NUL.mp4"] {
            assert!(!safe_name(n));
        }
    }

    #[tokio::test]
    async fn retries_only_the_interrupted_chunk_and_rejects_tampering() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let first = vec![0xA5; CHUNK_BYTES];
        let last = b"local fixture";
        let file = parse_file(
            Node {
                uuid: ID.into(),
                bucket: "fixture".into(),
                region: "test".into(),
                chunks: 2,
                version: 2,
            },
            FileFields {
                name: "fixture.bin".into(),
                size: (first.len() + last.len()) as u64,
                key: KEY.into(),
            },
        )
        .unwrap();
        let cipher = Aes256Gcm::new_from_slice(KEY.as_bytes()).unwrap();
        let packet = |i, data: &[u8]| {
            let nonce = [i; 12];
            let mut out = nonce.to_vec();
            out.extend(cipher.encrypt(Nonce::from_slice(&nonce), data).unwrap());
            out
        };
        let packets = [packet(0, &first), packet(1, last)];
        let server = std::thread::spawn(move || {
            for (i, status, corrupt) in [
                (0, 200, false),
                (1, 503, false),
                (1, 200, false),
                (1, 200, true),
            ] {
                let (mut socket, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with(&format!("GET /test/fixture/{ID}/{i} ")));
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let mut bytes = if status == 200 {
                    packets[i].clone()
                } else {
                    Vec::new()
                };
                if corrupt {
                    bytes[12] ^= 1;
                }
                write!(
                    socket,
                    "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                )
                .unwrap();
                socket.write_all(&bytes).unwrap();
            }
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let cancel = AtomicBool::new(false);
        assert_eq!(
            file.retry_at(&client, &base, 0, &cancel).await.unwrap(),
            first
        );
        assert_eq!(
            file.retry_at(&client, &base, 1, &cancel).await.unwrap(),
            last
        );
        assert!(file
            .retry_at(&client, &base, 1, &cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("authentication"));
        cancel.store(true, Ordering::Relaxed);
        assert!(file
            .retry_at(&client, &base, 0, &cancel)
            .await
            .unwrap_err()
            .to_string()
            .contains("cancelled"));
        server.join().unwrap();
    }
}
