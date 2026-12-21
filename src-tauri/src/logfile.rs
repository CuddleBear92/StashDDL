//! The log on disk: one text file a day in `logs/` next to the database
//! (`argonaut-2026-12-10.log`). Days before today are zipped
//! (`argonaut-2026-12-09.zip`) at start and when the day changes.
//!
//! Lines go to stderr as before and to the file. Lines written before the
//! data folder is known are kept and written once it is.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Serialize;

pub const DIR: &str = "logs";
const PREFIX: &str = "argonaut-";
const LEGACY_PREFIX: &str = "stashddl-";
/// Most of the log the viewer shows; the copy button gets the whole file.
const VIEW_BYTES: u64 = 2 * 1024 * 1024;

struct State {
    dir: Option<PathBuf>,
    /// Lines from before the folder was known.
    early: Vec<u8>,
    open: Option<(String, File)>,
}

static STATE: Mutex<State> = Mutex::new(State {
    dir: None,
    early: Vec::new(),
    open: None,
});

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

fn file_for(dir: &Path, day: &str) -> PathBuf {
    dir.join(format!("{PREFIX}{day}.log"))
}

/// What env_logger writes to.
pub struct Sink;

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = io::stderr().write_all(buf);
        let Ok(mut st) = STATE.lock() else {
            return Ok(buf.len());
        };
        let Some(dir) = st.dir.clone() else {
            if st.early.len() < 1024 * 1024 {
                st.early.extend_from_slice(buf);
            }
            return Ok(buf.len());
        };
        let day = today();
        if st.open.as_ref().is_none_or(|(d, _)| *d != day) {
            let new_day = st.open.is_some();
            st.open = OpenOptions::new()
                .create(true)
                .append(true)
                .open(file_for(&dir, &day))
                .ok()
                .map(|f| (day.clone(), f));
            if new_day {
                spawn_compress(dir);
            }
        }
        if let Some((_, f)) = st.open.as_mut() {
            let _ = f.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Ok(mut st) = STATE.lock() {
            if let Some((_, f)) = st.open.as_mut() {
                let _ = f.flush();
            }
        }
        Ok(())
    }
}

/// Start writing to `<data>/logs/`, with what was logged so far.
pub fn start(data: &Path) {
    let dir = data.join(DIR);
    if let Err(e) = fs::create_dir_all(&dir) {
        log::warn!("could not make the log folder {}: {e}", dir.display());
        return;
    }
    let early = {
        let Ok(mut st) = STATE.lock() else { return };
        st.dir = Some(dir.clone());
        std::mem::take(&mut st.early)
    };
    let _ = Sink.write(&early);
    spawn_compress(dir);
}

fn spawn_compress(dir: PathBuf) {
    std::thread::spawn(move || {
        if let Err(e) = compress_old(&dir, &today()) {
            log::warn!("zipping old logs: {e}");
        }
    });
}

/// Zip every day's log before `today`, then delete the text file.
fn compress_old(dir: &Path, today: &str) -> io::Result<usize> {
    let mut n = 0;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let Some(day) = day_of(&path, "log") else { continue };
        if day.as_str() >= today {
            continue;
        }
        let zip_path = dir.join(format!("{PREFIX}{day}.zip"));
        let name = format!("{PREFIX}{day}.log");
        // A zip from an earlier try that didn't finish is made again.
        let tmp = dir.join(format!("{PREFIX}{day}.zip.part"));
        {
            let mut zip = zip::ZipWriter::new(File::create(&tmp)?);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .large_file(true);
            zip.start_file(&name, opts).map_err(io::Error::other)?;
            io::copy(&mut File::open(&path)?, &mut zip)?;
            zip.finish().map_err(io::Error::other)?;
        }
        if zip_path.exists() {
            // Same day zipped before (the app ran past midnight twice):
            // keep both.
            let mut i = 2;
            let mut other = dir.join(format!("{PREFIX}{day}-{i}.zip"));
            while other.exists() {
                i += 1;
                other = dir.join(format!("{PREFIX}{day}-{i}.zip"));
            }
            fs::rename(&tmp, other)?;
        } else {
            fs::rename(&tmp, zip_path)?;
        }
        fs::remove_file(&path)?;
        n += 1;
    }
    Ok(n)
}

/// Recognize dated text logs from before and after the rename.
fn day_of(path: &Path, ext: &str) -> Option<String> {
    if path.extension()?.to_str()? != ext {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    let day = stem.strip_prefix(PREFIX).or_else(|| stem.strip_prefix(LEGACY_PREFIX))?;
    (day.len() == 10 && day.as_bytes()[4] == b'-').then(|| day.to_string())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogText {
    pub path: String,
    pub folder: String,
    pub text: String,
    /// Bytes left off the start (only when not `full`).
    pub cut: u64,
    pub size: u64,
}

/// Today's log (the newest there is). Without `full`, only its last 2 MB.
pub fn latest(data: &Path, full: bool) -> io::Result<LogText> {
    let dir = data.join(DIR);
    let mut path = file_for(&dir, &today());
    if !path.exists() {
        if let Some((_, p)) = fs::read_dir(&dir)?
            .flatten()
            .filter_map(|e| Some((day_of(&e.path(), "log")?, e.path())))
            .max()
        {
            path = p;
        }
    }
    let _ = Sink.flush();
    let mut f = File::open(&path)?;
    let size = f.metadata()?.len();
    let cut = if full { 0 } else { size.saturating_sub(VIEW_BYTES) };
    let mut bytes = Vec::new();
    if cut > 0 {
        use std::io::Seek;
        f.seek(io::SeekFrom::Start(cut))?;
    }
    f.read_to_end(&mut bytes)?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if cut > 0 {
        // Start on a whole line.
        if let Some(i) = text.find('\n') {
            text.drain(..=i);
        }
    }
    Ok(LogText {
        path: path.to_string_lossy().into_owned(),
        folder: dir.to_string_lossy().into_owned(),
        text,
        cut,
        size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_falls_back_to_the_newest_text_log() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(DIR);
        fs::create_dir(&dir).unwrap();
        fs::write(file_for(&dir, "2000-12-08"), "old\n").unwrap();
        fs::write(dir.join("stashddl-2002-12-03.zip"), "not a log").unwrap();
        fs::write(dir.join("stashddl-2001-01-02.log"), "new\n").unwrap();
        fs::write(dir.join("other.log"), "unrelated").unwrap();
        assert_eq!(latest(tmp.path(), false).unwrap().text, "new\n");
        let current = file_for(&dir, &today());
        assert_eq!(file_for(&dir, "2026-12-10"), dir.join("argonaut-2026-12-10.log"));
        fs::write(current, "today\n").unwrap();
        assert_eq!(latest(tmp.path(), false).unwrap().text, "today\n");
    }

    #[test]
    fn old_days_are_zipped_and_today_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let legacy = dir.join("stashddl-2026-12-08.log");
        fs::write(&legacy, "old line\n").unwrap();
        fs::write(dir.join("stashddl-2026-12-07.zip"), "existing archive").unwrap();
        fs::write(file_for(dir, "2026-12-10"), "today\n").unwrap();
        fs::write(dir.join("other.log"), "x").unwrap();
        assert_eq!(compress_old(dir, "2026-12-10").unwrap(), 1);
        assert!(!legacy.exists());
        assert_eq!(fs::read(dir.join("stashddl-2026-12-07.zip")).unwrap(), b"existing archive");
        assert!(file_for(dir, "2026-12-10").exists());
        assert!(dir.join("other.log").exists());
        let mut zip = zip::ZipArchive::new(File::open(dir.join("argonaut-2026-12-08.zip")).unwrap()).unwrap();
        let mut s = String::new();
        zip.by_name("argonaut-2026-12-08.log").unwrap().read_to_string(&mut s).unwrap();
        assert_eq!(s, "old line\n");
    }
}
