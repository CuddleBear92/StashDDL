//! Download-only measurements (not browsing, previews, or site API traffic).
use parking_lot::Mutex;
use r2d2_sqlite::rusqlite::{self, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::Duration;

use crate::db::{now, Db};
use crate::error::Result;

const HOUR: i64 = 3_600;
const DAY: i64 = HOUR * 24;
const RETAIN: i64 = DAY * 366 * 2;
const RAW_POINTS: usize = 15 * 60;
const SESSION_POINTS: usize = 720;

static ARRIVING: AtomicU64 = AtomicU64::new(0);
static STATS: LazyLock<Mutex<Stats>> = LazyLock::new(Default::default);
// Keep reads and flushes from double-counting a bucket.
static DISK: Mutex<()> = Mutex::new(());

#[derive(Debug, Default, Clone, Copy)]
struct Bucket {
    bytes: u64,
    files: u64,
    seconds: u64,
}

impl Bucket {
    fn add(&mut self, other: Self) {
        self.bytes += other.bytes;
        self.files += other.files;
        self.seconds += other.seconds;
    }
}

#[derive(Default)]
struct Stats {
    started: i64,
    session: BTreeMap<i64, Bucket>,
    session_seconds: i64,
    pending: BTreeMap<i64, Bucket>,
    raw: VecDeque<(i64, u64)>,
    speed: BTreeMap<i64, Bucket>,
    speed_seconds: i64,
}

fn floor(at: i64, interval: i64) -> i64 {
    at - at.rem_euclid(interval)
}

pub fn transferred(n: usize) {
    ARRIVING.fetch_add(n as u64, Ordering::Relaxed);
}

pub fn completed() {
    let mut stats = STATS.lock();
    add(&mut stats, now(), Bucket { files: 1, ..Default::default() });
}

fn add(stats: &mut Stats, at: i64, value: Bucket) {
    let hour = floor(at, HOUR);
    push(&mut stats.session, &mut stats.session_seconds, at, value);
    stats.pending.entry(hour).or_default().add(value);
    let oldest = floor(at - RETAIN, HOUR);
    while stats.pending.first_key_value().is_some_and(|(&t, _)| t < oldest) {
        stats.pending.pop_first();
    }
}

pub fn sample(at: i64, elapsed: Duration) {
    let mut stats = STATS.lock();
    let bytes = ARRIVING.swap(0, Ordering::Relaxed);
    // A stalled or sleeping app hasn't measured the intervening seconds.
    let observed = elapsed <= Duration::from_secs(3);
    if bytes != 0 || observed {
        add(&mut stats, at, Bucket { bytes, seconds: u64::from(observed), ..Default::default() });
    }
    if !observed {
        return;
    }
    let rate = (bytes as f64 / elapsed.as_secs_f64().max(0.001)).round() as u64;
    stats.raw.push_back((at, rate));
    while stats.raw.len() > RAW_POINTS {
        stats.raw.pop_front();
    }
    let Stats { speed, speed_seconds, .. } = &mut *stats;
    push(speed, speed_seconds, at, Bucket { bytes: rate, seconds: 1, files: 0 });
}

/// Older session samples are combined in wider buckets instead of being dropped.
fn push(points: &mut BTreeMap<i64, Bucket>, width: &mut i64, at: i64, value: Bucket) {
    *width = (*width).max(60);
    points.entry(floor(at, *width)).or_default().add(value);
    if points.len() > SESSION_POINTS {
        *width *= 2;
        for (at, value) in std::mem::take(points) {
            points.entry(floor(at, *width)).or_default().add(value);
        }
    }
}

pub fn start(db: Db) {
    STATS.lock().started = now();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(60));
        if let Err(err) = flush(&db, false) {
            log::warn!("download history could not be saved: {err}");
        }
    });
}

pub fn flush(db: &Db, exiting: bool) -> Result<()> {
    let _disk = DISK.lock();
    let pending = {
        let mut stats = STATS.lock();
        if exiting {
            let bytes = ARRIVING.swap(0, Ordering::Relaxed);
            if bytes != 0 {
                add(&mut stats, now(), Bucket { bytes, ..Default::default() });
            }
        }
        // A partial idle hour is still available to the live chart. Save it
        // once the hour closes, unless transfer data or a clean exit needs a flush.
        if !exiting {
            let hour = floor(now(), HOUR);
            if !stats.pending.iter().any(|(&at, b)| at < hour || b.bytes != 0 || b.files != 0) {
                return Ok(());
            }
        }
        std::mem::take(&mut stats.pending)
    };
    if pending.is_empty() {
        return Ok(());
    }
    if let Err(err) = persist(db, &pending) {
        let mut stats = STATS.lock();
        for (at, value) in pending {
            stats.pending.entry(at).or_default().add(value);
        }
        return Err(err);
    }
    Ok(())
}

fn persist(db: &Db, buckets: &BTreeMap<i64, Bucket>) -> Result<()> {
    let mut conn = db.conn()?;
    let tx = conn.write_transaction()?;
    write_buckets(&tx, buckets)?;
    tx.execute("DELETE FROM download_history_hours WHERE hour < ?1", [floor(now() - RETAIN, HOUR)])?;
    tx.commit()?;
    Ok(())
}

fn write_buckets(conn: &rusqlite::Connection, buckets: &BTreeMap<i64, Bucket>) -> rusqlite::Result<()> {
    let mut st = conn.prepare_cached(
        "INSERT INTO download_history_hours (hour, bytes, files, seconds) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(hour) DO UPDATE SET bytes = bytes + excluded.bytes,
           files = files + excluded.files, seconds = seconds + excluded.seconds",
    )?;
    let sqlite_int = |n| i64::try_from(n).unwrap_or(i64::MAX);
    for (&at, b) in buckets {
        st.execute(params![at, sqlite_int(b.bytes), sqlite_int(b.files), sqlite_int(b.seconds)])?;
    }
    Ok(())
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub enum Metric { Speed, Data, Files }

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Range { Minute, QuarterHour, Session, Week, Month, Year }

impl Range {
    fn window(self) -> i64 {
        match self {
            Self::Minute => 60,
            Self::QuarterHour => 15 * 60,
            Self::Week => DAY * 7,
            Self::Month => DAY * 30,
            Self::Year => DAY * 365,
            Self::Session => 0,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct History {
    from: i64,
    to: i64,
    bucket_seconds: i64,
    /// Fewer points than slots means some periods were not measured.
    points: Vec<(i64, u64, u64)>,
    /// Sum of the displayed buckets (not a saved-file total for data).
    total: u64,
}

pub fn history(db: &Db, metric: Metric, range: Range, end: Option<i64>) -> Result<History> {
    let at = now();
    if matches!(metric, Metric::Speed) {
        let stats = STATS.lock();
        if range == Range::Session {
            let width = stats.speed_seconds.max(60);
            return Ok(to_history(
                stats.speed.first_key_value().map_or(at, |(&t, _)| t),
                at, width,
                stats.speed.iter().map(|(&at, b)| (at, b.bytes / b.seconds.max(1), b.seconds)).collect(),
            ));
        }
        let seconds = if range == Range::Minute { 60 } else { 15 * 60 };
        return Ok(to_history(at - seconds, at, 1,
            stats.raw.iter().filter(|&&(t, _)| t > at - seconds && t <= at).map(|&(t, rate)| (t, rate, 1)).collect()));
    }
    let session = range == Range::Session;
    let bucket;
    let mut rows = BTreeMap::<i64, Bucket>::new();
    let to = if session { at } else { end.unwrap_or(at).clamp(at - RETAIN + DAY, at) };
    let from;
    if session {
        let stats = STATS.lock();
        bucket = stats.session_seconds.max(60);
        from = stats.started.min(at);
        rows.clone_from(&stats.session);
    } else {
        bucket = if range == Range::Week { HOUR } else { DAY };
        from = floor((to - range.window().max(DAY * 7)).max(at - RETAIN), bucket);
        let _disk = DISK.lock();
        let conn = db.conn()?;
        let mut st = conn.prepare_cached(
            "SELECT hour, bytes, files, seconds FROM download_history_hours WHERE hour >= ?1 AND hour < ?2",
        )?;
        let stored = st.query_map(params![from, to], |r| {
            let count = |column| r.get::<_, i64>(column).map(|n| n.max(0) as u64);
            Ok((r.get(0)?, Bucket { bytes: count(1)?, files: count(2)?, seconds: count(3)? }))
        })?;
        for row in stored {
            let (hour, count) = row?;
            rows.insert(hour, count);
        }
        for (&hour, &count) in STATS.lock().pending.range(from..to) {
            rows.entry(hour).or_default().add(count);
        }
    }
    let mut aggregate = BTreeMap::<i64, (u64, u64)>::new();
    for (hour, value) in rows {
        let entry = aggregate.entry(floor(hour, bucket).max(from)).or_default();
        entry.0 += if matches!(metric, Metric::Data) { value.bytes } else { value.files };
        entry.1 += value.seconds;
    }
    Ok(to_history(from, to, bucket, aggregate.into_iter().map(|(at, (value, seconds))| (at, value, seconds)).collect()))
}

fn to_history(from: i64, to: i64, bucket_seconds: i64, points: Vec<(i64, u64, u64)>) -> History {
    let total = points.iter().map(|(_, v, _)| v).sum();
    History { from, to, bucket_seconds, points, total }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hourly_totals_survive_reopen_without_filling_offline_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let db = Db::open(&path).unwrap();
        let hour = floor(now() - DAY, HOUR);
        // This fixture only reads disk; parallel tests may record live telemetry.
        let end = Some(hour + HOUR);
        write_buckets(&db.conn().unwrap(), &BTreeMap::from([
            (hour - DAY, Bucket { bytes: 70, files: 0, seconds: 1 }),
            (hour, Bucket { bytes: 140, files: 1, seconds: 1 }),
        ])).unwrap();
        write_buckets(&db.conn().unwrap(), &BTreeMap::from([
            (hour, Bucket { bytes: 10, files: 1, seconds: 1 }),
        ])).unwrap();
        drop(db);
        let db = Db::open(&path).unwrap();
        let data = history(&db, Metric::Data, Range::Week, end).unwrap();
        let files = history(&db, Metric::Files, Range::Week, end).unwrap();
        assert_eq!(data.points, vec![(hour - DAY, 70, 1), (hour, 150, 2)]);
        assert_eq!(files.points, vec![(hour - DAY, 0, 1), (hour, 2, 2)]);
        assert_eq!((data.total, files.total), (220, 2));

        let mut session = BTreeMap::new();
        let mut width = 60;
        for i in 0..=SESSION_POINTS {
            push(&mut session, &mut width, hour + i as i64 * 60,
                Bucket { bytes: 1, files: 1, seconds: 1 });
        }
        assert_eq!(width, 120);
        assert!(session.len() <= SESSION_POINTS);
        assert_eq!(session.values().map(|b| b.files).sum::<u64>(), SESSION_POINTS as u64 + 1);
    }
}
