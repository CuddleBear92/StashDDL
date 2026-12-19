//! A download speed limit shared by every running download.
//!
//! Downloads call [`Throttle::take`] for each chunk they read. Reading
//! slower lets TCP slow the server down, so the limit holds for the
//! connection, not just for writing to disk. The limit can change at any
//! time and running downloads follow it within a fraction of a second.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct Throttle {
    /// Bytes per second; 0 = no limit.
    rate: AtomicU64,
    /// Bytes that may be read right now (negative: borrowed ahead), and when
    /// that was last worked out.
    bucket: Mutex<(f64, Instant)>,
}

impl Default for Throttle {
    fn default() -> Self {
        Throttle {
            rate: AtomicU64::new(0),
            bucket: Mutex::new((0.0, Instant::now())),
        }
    }
}

/// The longest one wait lasts before the limit is read again.
const MAX_WAIT: Duration = Duration::from_millis(250);

impl Throttle {
    pub fn set_rate(&self, bytes_per_sec: u64) {
        self.rate.store(bytes_per_sec, Ordering::Relaxed);
    }

    /// Wait until `n` more bytes may be read.
    pub async fn take(&self, n: usize) {
        crate::activity::received(n);
        crate::download_history::transferred(n);
        loop {
            let rate = self.rate.load(Ordering::Relaxed);
            let wait = {
                let mut b = self.bucket.lock().unwrap();
                let now = Instant::now();
                if rate == 0 {
                    *b = (0.0, now);
                    return;
                }
                let rate = rate as f64;
                // At most a quarter second saved up, so a burst after a
                // quiet spell stays small.
                b.0 = (b.0 + now.duration_since(b.1).as_secs_f64() * rate).min(rate / 4.0);
                b.1 = now;
                if b.0 >= 0.0 {
                    b.0 -= n as f64;
                    return;
                }
                Duration::from_secs_f64(-b.0 / rate)
            };
            tokio::time::sleep(wait.min(MAX_WAIT)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn holds_the_rate_across_downloads() {
        let t = Arc::new(Throttle::default());
        t.set_rate(400_000);
        let start = Instant::now();
        // Four downloads reading 200 KB each in 16 KB chunks: 800 KB at
        // 400 KB/s is about 2 s (less the quarter second saved up front).
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let t = t.clone();
            tasks.push(tokio::spawn(async move {
                for _ in 0..(200_000 / 16_384 + 1) {
                    t.take(16_384).await;
                }
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        let secs = start.elapsed().as_secs_f64();
        assert!((1.5..2.6).contains(&secs), "took {secs}s");
    }

    #[tokio::test]
    async fn no_limit_and_lifting_the_limit() {
        let t = Arc::new(Throttle::default());
        let start = Instant::now();
        for _ in 0..1000 {
            t.take(1 << 20).await;
        }
        assert!(start.elapsed() < Duration::from_millis(100));
        // A slow limit, then lifted while a download waits.
        t.set_rate(1_000);
        t.take(1_000_000).await;
        let t2 = t.clone();
        let waiting = tokio::spawn(async move { t2.take(1).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        t.set_rate(0);
        tokio::time::timeout(Duration::from_millis(500), waiting)
            .await
            .expect("follows the new limit")
            .unwrap();
    }
}
