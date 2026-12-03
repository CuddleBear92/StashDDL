//! MEGA's proof-of-work challenge (added for StashDDL; not in mega 0.8.0).
//!
//! The API answers some requests (login, for one) with HTTP 402 and a header
//! `X-Hashcash: 1:<easiness>:<timestamp>:<token>`. The answer is a 4-byte
//! prefix such that SHA-256(prefix ++ token * 262144) starts with a 32-bit
//! big-endian number no larger than a threshold derived from the easiness.
//! It is sent back as `X-Hashcash: 1:<token>:<prefix>`.

use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

const REPEATS: usize = 262_144;

/// The header value answering `challenge`, or `None` if it isn't one we
/// understand.
pub(crate) fn solve(challenge: &str) -> Option<String> {
    let mut parts = challenge.trim().split(':');
    let (version, easiness, _ts, token) =
        (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if version != "1" {
        return None;
    }
    let easiness: u32 = easiness.parse().ok().filter(|e| *e <= 255)?;
    let token_bytes = BASE64_URL_SAFE_NO_PAD.decode(token).ok()?;
    if token_bytes.len() != 48 {
        return None;
    }
    let prefix = find_prefix(easiness, &token_bytes)?;
    Some(format!("1:{token}:{}", BASE64_URL_SAFE_NO_PAD.encode(prefix)))
}

fn threshold(easiness: u32) -> u32 {
    (((easiness & 63) << 1) + 1) << ((easiness >> 6) * 7 + 3)
}

fn find_prefix(easiness: u32, token: &[u8]) -> Option<[u8; 4]> {
    let threshold = threshold(easiness);
    let mut buf = vec![0u8; 4 + REPEATS * token.len()];
    for chunk in buf[4..].chunks_exact_mut(token.len()) {
        chunk.copy_from_slice(token);
    }
    for n in 0..=u32::MAX {
        buf[..4].copy_from_slice(&n.to_be_bytes());
        let hash = Sha256::digest(&buf);
        if u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]]) <= threshold {
            return Some(n.to_be_bytes());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thresholds() {
        assert_eq!(threshold(192), 1 << 24);
        assert_eq!(threshold(0), 1 << 3);
    }

    #[test]
    fn answers_are_checkable() {
        let token = [7u8; 48];
        // The easiest setting MEGA can send, to keep the test quick.
        let p = find_prefix(255, &token).unwrap();
        let mut buf = p.to_vec();
        for _ in 0..REPEATS {
            buf.extend_from_slice(&token);
        }
        let h = Sha256::digest(&buf);
        assert!(u32::from_be_bytes([h[0], h[1], h[2], h[3]]) <= threshold(255));
    }
}
