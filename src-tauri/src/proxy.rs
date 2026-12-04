//! The network proxy setting, applied to every HTTP client the app builds.

use reqwest::{ClientBuilder, Proxy};

use crate::error::{Error, Result};
use crate::settings::ProxySettings;

/// The proxy's URL, with its login (for "manual" mode with a host set).
pub fn url(p: &ProxySettings) -> Result<Option<url::Url>> {
    if p.mode != "manual" || p.host.trim().is_empty() {
        return Ok(None);
    }
    let scheme = match p.scheme.as_str() {
        s @ ("http" | "https" | "socks5" | "socks5h") => s,
        other => return Err(Error::other(format!("unknown proxy type “{other}”"))),
    };
    let host = p
        .host
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .trim_start_matches("socks5h://")
        .trim_start_matches("socks5://")
        .trim_end_matches('/');
    let mut u = url::Url::parse(&format!("{scheme}://{host}:{}", p.port))
        .map_err(|e| Error::other(format!("proxy address: {e}")))?;
    if !p.username.is_empty() {
        u.set_username(&p.username)
            .map_err(|_| Error::other("proxy user name can't be used"))?;
        u.set_password(Some(&p.password))
            .map_err(|_| Error::other("proxy password can't be used"))?;
    }
    Ok(Some(u))
}

/// `b` with the proxy setting applied.
pub fn apply(b: ClientBuilder, p: &ProxySettings) -> Result<ClientBuilder> {
    match p.mode.as_str() {
        "none" => Ok(b.no_proxy()),
        "manual" => {
            let Some(u) = url(p)? else {
                return Err(Error::other("enter the proxy's address"));
            };
            let mut proxy = Proxy::all(u.as_str())?;
            if !p.username.is_empty() && u.scheme().starts_with("http") {
                proxy = proxy.basic_auth(&p.username, &p.password);
            }
            proxy = proxy.no_proxy(reqwest::NoProxy::from_string(&p.bypass));
            Ok(b.proxy(proxy))
        }
        // reqwest follows the system proxy settings (and HTTP_PROXY / NO_PROXY ...) itself.
        _ => Ok(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_proxy_urls() {
        let mut p = ProxySettings {
            mode: "manual".into(),
            scheme: "socks5h".into(),
            host: "proxy.example.com".into(),
            port: 1080,
            username: "me".into(),
            password: "p@ss:word".into(),
            ..Default::default()
        };
        let u = url(&p).unwrap().unwrap();
        assert_eq!(u.scheme(), "socks5h");
        assert_eq!(u.host_str(), Some("proxy.example.com"));
        assert_eq!(u.port(), Some(1080));
        assert_eq!(u.username(), "me");
        assert!(apply(reqwest::Client::builder(), &p)
            .unwrap()
            .build()
            .is_ok());
        p.host = "http://10.0.0.2/".into();
        p.scheme = "http".into();
        p.username.clear();
        assert_eq!(url(&p).unwrap().unwrap().as_str(), "http://10.0.0.2:1080/");
        p.mode = "system".into();
        assert!(url(&p).unwrap().is_none());
        p.mode = "manual".into();
        p.host.clear();
        assert!(apply(reqwest::Client::builder(), &p).is_err());
    }

    /// Requests go to the proxy, with its login.
    #[tokio::test]
    async fn requests_go_through_the_proxy() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        let p = ProxySettings {
            mode: "manual".into(),
            scheme: "http".into(),
            host: "127.0.0.1".into(),
            port,
            username: "me".into(),
            password: "secret".into(),
            bypass: String::new(),
        };
        let c = apply(reqwest::Client::builder(), &p)
            .unwrap()
            .build()
            .unwrap();
        let body = c
            .get("http://files.example.invalid/a.png")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(body, "ok");
        let req = seen.await.unwrap();
        assert!(
            req.starts_with("GET http://files.example.invalid/a.png"),
            "{req}"
        );
        // "me:secret"
        assert!(
            req.to_ascii_lowercase()
                .contains("proxy-authorization: basic bwu6c2vjcmv0"),
            "{req}"
        );
    }
}
