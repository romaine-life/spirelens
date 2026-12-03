//! Ingest: every configured source read into the database incrementally. A file or recording
//! directory whose fingerprint matches the last ingest is not re-read; malformed inputs are
//! skipped with a warning, and only database errors abort. The runs table is refreshed from
//! the source tables at the end.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Read;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use sha2::{Digest, Sha256};

use super::{Col, Error, Result, Sv, path_err};
use crate::gopath;

/// The sources. Empty fields are skipped; the command fills them with the real %APPDATA%
/// locations by default.
#[derive(Default, Clone)]
pub struct IngestOptions {
    pub replays_dir: String,
    pub history_dirs: Vec<String>,
    pub spirelens_runs_dir: String,
    /// Re-ingest every source even when its fingerprint is unchanged.
    pub force: bool,
}

/// What one source kind did.
#[derive(Default, Debug, Clone)]
pub struct SourceReport {
    /// Files or directories found.
    pub seen: i64,
    /// (Re)read and written.
    pub ingested: i64,
    /// Fingerprint matched, skipped.
    pub unchanged: i64,
    /// Could not be read or parsed; skipped with a warning.
    pub failed: i64,
    pub notes: BTreeMap<String, i64>,
}

impl SourceReport {
    pub fn note(&mut self, key: &str, n: i64) {
        *self.notes.entry(key.to_string()).or_insert(0) += n;
    }
}

/// The per-source result of one ingest.
#[derive(Default, Debug, Clone)]
pub struct IngestReport {
    pub recordings: SourceReport,
    pub history: SourceReport,
    pub spirelens: SourceReport,
    pub runs: i64,
    /// Nanoseconds.
    pub elapsed: i64,
}

pub struct Ingester<'a> {
    pub db: &'a Connection,
    pub opts: &'a IngestOptions,
    pub now: String,
    pub warn: &'a mut dyn FnMut(String),
}

impl Ingester<'_> {
    pub fn warnf(&mut self, text: String) {
        (self.warn)(text);
    }
}

/// Reads every configured source into db. `warn` receives one line per skipped or
/// malformed input.
pub fn ingest(
    db: &Connection,
    opts: &IngestOptions,
    warn: &mut dyn FnMut(String),
) -> Result<IngestReport> {
    let start = Instant::now();
    let mut ing = Ingester {
        db,
        opts,
        now: crate::gotime::now_utc(),
        warn,
    };
    let mut report = IngestReport::default();
    if !opts.history_dirs.is_empty() {
        super::history::ingest_history(&mut ing, &opts.history_dirs, &mut report.history)
            .map_err(|e| Error(format!("history: {e}")))?;
    }
    if !opts.spirelens_runs_dir.is_empty() {
        super::spirelens::ingest_spirelens_runs(
            &mut ing,
            &opts.spirelens_runs_dir,
            &mut report.spirelens,
        )
        .map_err(|e| Error(format!("spirelens runs: {e}")))?;
    }
    if !opts.replays_dir.is_empty() {
        super::recording::ingest_recordings(&mut ing, &opts.replays_dir, &mut report.recordings)
            .map_err(|e| Error(format!("recordings: {e}")))?;
    }
    let n = super::runs::refresh_runs(db).map_err(|e| Error(format!("refresh runs: {e}")))?;
    report.runs = n;
    report.elapsed = start.elapsed().as_nanos() as i64;
    Ok(report)
}

// ----------------------------------------------------------- source tracking

#[derive(Clone, Debug)]
pub struct SourceRow {
    pub size: i64,
    pub mtime_ns: i64,
    pub fingerprint: String,
    pub status: String,
    pub start_time: Option<i64>,
}

impl SourceRow {
    /// Whether a file's size and mtime still match what was ingested.
    pub fn unchanged(&self, size: i64, mtime_ns: i64) -> bool {
        self.size == size && self.mtime_ns == mtime_ns
    }
}

pub fn load_sources(db: &Connection, kind: &str) -> Result<HashMap<String, SourceRow>> {
    let rows = super::query_all(
        db,
        "SELECT path, size, mtime_ns, fingerprint, status, game_start_time FROM source_files WHERE kind = ?",
        &[&kind],
    )?;
    let mut out = HashMap::new();
    for r in rows {
        let int = |i: usize, name: &str| -> Result<i64> {
            match r[i].ni() {
                Ok(Some(v)) => Ok(v),
                Ok(None) => Err(super::scan_err(
                    i,
                    name,
                    "converting NULL to int64 is unsupported".into(),
                )),
                Err(e) => Err(super::scan_err(i, name, e)),
            }
        };
        let text = |i: usize, name: &str| -> Result<String> {
            r[i].ns().ok_or_else(|| {
                super::scan_err(i, name, "converting NULL to string is unsupported".into())
            })
        };
        let path = text(0, "path")?;
        let row = SourceRow {
            size: int(1, "size")?,
            mtime_ns: int(2, "mtime_ns")?,
            fingerprint: text(3, "fingerprint")?,
            status: text(4, "status")?,
            start_time: r[5]
                .ni()
                .map_err(|e| super::scan_err(5, "game_start_time", e))?,
        };
        out.insert(path, row);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub fn put_source(
    x: &Connection,
    now: &str,
    path: &str,
    kind: &str,
    size: i64,
    mtime_ns: i64,
    fingerprint: &str,
    start_time: Option<i64>,
    status: &str,
    message: &str,
) -> Result<()> {
    x.prepare_cached(
        "
		INSERT INTO source_files (path, kind, size, mtime_ns, fingerprint, game_start_time, status, message, ingested_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
		ON CONFLICT(path) DO UPDATE SET
			kind = excluded.kind, size = excluded.size, mtime_ns = excluded.mtime_ns,
			fingerprint = excluded.fingerprint, game_start_time = excluded.game_start_time,
			status = excluded.status, message = excluded.message, ingested_at = excluded.ingested_at",
    )?
    .execute(rusqlite::params![
        Sv::from(path),
        Sv::from(kind),
        size,
        mtime_ns,
        Sv::from(fingerprint),
        Sv::from(start_time),
        Sv::from(status),
        super::null_string(message),
        Sv::from(now),
    ])?;
    Ok(())
}

/// Runs one statement with Go-bound values.
pub fn exec(x: &Connection, sql: &str, params: &[Sv]) -> Result<()> {
    x.prepare_cached(sql)?
        .execute(rusqlite::params_from_iter(params.iter()))?;
    Ok(())
}

// ------------------------------------------------------------------- helpers

pub fn sha256_hex(b: &[u8]) -> String {
    let sum = Sha256::digest(b);
    let mut s = String::with_capacity(64);
    for byte in sum {
        s.push_str(&format!("{byte:02x}"));
    }
    s
}

/// A file's size and modification time in Unix nanoseconds, as Go's FileInfo gives them.
pub fn size_mtime(m: &fs::Metadata) -> (i64, i64) {
    let mtime = match m.modified() {
        Ok(t) => match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_nanos() as i64,
            Err(e) => -(e.duration().as_nanos() as i64),
        },
        Err(_) => 0,
    };
    (m.len() as i64, mtime)
}

/// Unix nanoseconds as a SystemTime.
pub fn system_time(ns: i64) -> SystemTime {
    if ns >= 0 {
        UNIX_EPOCH + std::time::Duration::from_nanos(ns as u64)
    } else {
        UNIX_EPOCH - std::time::Duration::from_nanos(ns.unsigned_abs())
    }
}

/// os.Stat with Go's error text.
pub fn stat(path: &str) -> std::result::Result<fs::Metadata, String> {
    if path.is_empty() && cfg!(windows) {
        return Err("Stat : The system cannot find the path specified.".to_string());
    }
    fs::metadata(gopath::os_path(path)).map_err(|e| {
        path_err(
            if cfg!(windows) {
                "GetFileAttributesEx"
            } else {
                "stat"
            },
            path,
            &e,
        )
    })
}

/// Reads a file and the size and mtime of what was read.
pub fn read_file_stable(path: &str) -> std::result::Result<(Vec<u8>, i64, i64), String> {
    let mut f = fs::File::open(gopath::os_path(path)).map_err(|e| path_err("open", path, &e))?;
    let m = f.metadata().map_err(|e| path_err("stat", path, &e))?;
    let (size, mtime) = size_mtime(&m);
    let mut b = Vec::with_capacity(size.max(0) as usize);
    f.read_to_end(&mut b)
        .map_err(|e| path_err("read", path, &e))?;
    Ok((b, size, mtime))
}

pub fn int_col(c: &Col, i: usize, name: &str) -> Result<i64> {
    match c.ni() {
        Ok(Some(v)) => Ok(v),
        Ok(None) => Err(super::scan_err(
            i,
            name,
            "converting NULL to int64 is unsupported".into(),
        )),
        Err(e) => Err(super::scan_err(i, name, e)),
    }
}

/// Go's marshalJSON of a []string: compact JSON, or NULL for a nil or empty list.
pub fn marshal_strings(v: &Option<Vec<String>>) -> Sv {
    match v {
        Some(items) if !items.is_empty() => {
            let mut w = crate::gojson::W::new(true);
            w.b.push(b'[');
            for (i, s) in items.iter().enumerate() {
                if i > 0 {
                    w.b.push(b',');
                }
                w.str(s);
            }
            w.b.push(b']');
            Sv::Text(w.b)
        }
        _ => Sv::Null,
    }
}
