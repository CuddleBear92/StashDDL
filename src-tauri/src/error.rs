use serde::{Serialize, Serializer};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("network error: {0}")]
    Http(#[source] reqwest::Error),
    #[error("Network is paused")]
    NetworkPaused,
    #[error("database error: {0}")]
    Db(#[from] r2d2_sqlite::rusqlite::Error),
    #[error("database pool error: {0}")]
    Pool(#[from] r2d2::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{site} returned HTTP {status}: {message}")]
    Api {
        site: String,
        status: u16,
        message: String,
    },
    #[error("not logged in to {0}")]
    Unauthorized(String),
    #[error("not found")]
    NotFound,
    /// The file server can't be reached at all (outage); retried slowly.
    #[error("{0}")]
    Unreachable(String),
    #[error("{0}")]
    Other(String),
    /// A Hydrus client the file goes to has it already (its SHA-256): no
    /// need to download it.
    #[error("already in Hydrus")]
    InHydrus(String),
    /// The user deleted the file in Hydrus (its SHA-256, the client's name).
    #[error("deleted in Hydrus ({1})")]
    DeletedInHydrus(String, String),
    /// The user blocked this file ("Never download this file"; its SHA-256).
    #[error("blocked by you")]
    Blocked(String),
    /// The downloaded file is the same as one already in the post (another
    /// host's copy); holds that file's path.
    #[error("same file as {0}")]
    Duplicate(String),
    /// Another site's copy of the file, already at its place, is at least
    /// as large (better quality): it stays. Holds its path.
    #[error("a larger copy is already at {0}")]
    Smaller(String),
    /// The file host said to slow down or that a download quota is used up:
    /// every file from it waits (`wait` seconds when the host said).
    #[error("{message}")]
    SourceLimit { wait: Option<u64>, message: String },
}

// Requests can carry API keys and session IDs in their URL. Strip the URL
// at the shared conversion boundary so IPC, logs and callers that inspect
// the underlying HTTP error all get the same safe value.
impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }
}

impl From<crate::network_gate::Paused> for Error {
    fn from(_: crate::network_gate::Paused) -> Self {
        Self::NetworkPaused
    }
}

impl Error {
    pub fn other(msg: impl Into<String>) -> Self {
        Error::Other(msg.into())
    }

    pub fn source_limit(wait: Option<u64>, message: impl Into<String>) -> Self {
        Error::SourceLimit {
            wait,
            message: message.into(),
        }
    }
}

/// Errors cross the IPC boundary as plain strings.
impl Serialize for Error {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn request_error_does_not_expose_credentials() {
        let error = reqwest::Client::new()
            .get("ftp://example.invalid/?api_key=fixture-key&sid=fixture-session")
            .send()
            .await
            .unwrap_err();
        // Unsupported schemes fail locally without opening a connection.
        assert!(error.url().is_some());
        let error = Error::from(error);
        let message = format!("{error} {error:?}");
        assert!(!message.contains("fixture-key"));
        assert!(!message.contains("fixture-session"));
        assert!(!message.contains("example.invalid"));
    }
}
