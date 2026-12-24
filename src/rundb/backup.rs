//! The NAS backup: recordings and stat records mirrored, and a daily database snapshot. It
//! never deletes or truncates anything at the destination (keep-everything; a local delete
//! must not propagate), and every file lands through a temp name plus rename, so a partial
//! copy never looks complete.

use std::fs;
use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Local, Utc};
use rusqlite::Connection;

use super::ingest::{size_mtime, system_time};
use super::{mkdir_all, path_err};
use crate::gojson::{self, Dec, W};
use crate::gopath;
use crate::gotime;

/// The user's Synology share (decided 2026-10-16). The UNC path, not the S: drive letter,
/// so it works without the mapping.
#[cfg(windows)]
pub const DEFAULT_BACKUP_TO: &str = r"\\NelsonNAS\files\Games\SpireLens";
/// The same share where the Linux PCs mount it. /mnt/files belongs to root, so with the share
/// not mounted the backup reports "unreachable" instead of filling the local disk.
#[cfg(not(windows))]
pub const DEFAULT_BACKUP_TO: &str = "/mnt/files/Games/SpireLens";

/// spirelens-db.json next to the database. Every field is optional.
#[derive(Default, Debug)]
pub struct Config {
    /// The backup destination. None means DEFAULT_BACKUP_TO; "" disables backups.
    pub backup_to: Option<String>,
}

/// spirelens-db.json in the database's directory.
pub fn config_path(db_path: &str) -> String {
    gopath::join2(&gopath::dir(db_path), "spirelens-db.json")
}

/// Reads spirelens-db.json; a missing file is an empty config. On a decode error the config
/// holds what Go's decode had filled in, beside the error.
pub fn load_config(db_path: &str) -> (Config, Option<String>) {
    let mut c = Config::default();
    let path = config_path(db_path);
    let b = match fs::read(gopath::os_path(&path)) {
        Ok(b) => b,
        Err(e) if super::not_exist(&e) => return (c, None),
        Err(e) => return (c, Some(path_err("open", &path, &e))),
    };
    let err = gojson::parse(&b).and_then(|v| {
        let mut d = Dec::new(&b);
        d.object(&v, "Config", "rundb.Config", &["backup_to"], |d, _, v| {
            d.opt_string(v, &mut c.backup_to)
        });
        d.finish()
    });
    (c, err.err().map(|e| format!("{path}: {e}")))
}

/// The precedence flag > config file > default. `flag` is None when --backup-to was not
/// given. "" means disabled.
pub fn resolve_backup_to(flag: Option<&str>, cfg: &Config) -> String {
    if let Some(f) = flag {
        return go_trim_space(f);
    }
    if let Some(c) = &cfg.backup_to {
        return go_trim_space(c);
    }
    DEFAULT_BACKUP_TO.to_string()
}

fn go_trim_space(s: &str) -> String {
    String::from_utf8_lossy(super::trim_space(s.as_bytes())).into_owned()
}

/// What to back up and where.
#[derive(Default)]
pub struct BackupOptions<'a> {
    /// Backup root; "" disables.
    pub dest: String,
    /// Mirrored to <dest>\replays.
    pub replays_dir: String,
    /// *.json mirrored to <dest>\runs.
    pub spirelens_runs_dir: String,
    /// Snapshotted to <dest>\db, at most once a day.
    pub db_path: String,
    pub db: Option<&'a Connection>,
    /// How many dated database snapshots to keep (default 5).
    pub keep_db_snapshots: usize,
    /// Bounds the reachability probe (default 15 s): an offline SMB host can otherwise block
    /// a stat for a minute.
    pub reach_timeout: Option<Duration>,
    pub now: Option<fn() -> SystemTime>,
}

/// One backup's result, also kept as last-backup.json for the web page.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct BackupReport {
    /// ok | partial | unreachable | disabled | failed
    pub status: String,
    pub message: String,
    pub dest: String,
    pub started_at_utc: String,
    pub finished_at_utc: String,
    pub duration_ms: i64,
    pub files_checked: i64,
    pub files_copied: i64,
    pub bytes_copied: i64,
    pub files_failed: i64,
    /// Append-only files that shrank locally; the NAS copy was kept.
    pub shrunk_kept: i64,
    /// The file written this run, if any.
    pub db_snapshot: String,
    pub last_success_utc: String,
}

impl BackupReport {
    /// The report as Go's encoding/json wrote it (omitempty on the optional fields).
    pub fn write_json(&self, w: &mut W) {
        let mut first = true;
        w.b.push(b'{');
        w.key(&mut first, "status");
        w.str(&self.status);
        if !self.message.is_empty() {
            w.key(&mut first, "message");
            w.str(&self.message);
        }
        w.key(&mut first, "dest");
        w.str(&self.dest);
        w.key(&mut first, "started_at_utc");
        w.str(&self.started_at_utc);
        w.key(&mut first, "finished_at_utc");
        w.str(&self.finished_at_utc);
        w.key(&mut first, "duration_ms");
        w.i64(self.duration_ms);
        w.key(&mut first, "files_checked");
        w.i64(self.files_checked);
        w.key(&mut first, "files_copied");
        w.i64(self.files_copied);
        w.key(&mut first, "bytes_copied");
        w.i64(self.bytes_copied);
        w.key(&mut first, "files_failed");
        w.i64(self.files_failed);
        if self.shrunk_kept != 0 {
            w.key(&mut first, "shrunk_kept");
            w.i64(self.shrunk_kept);
        }
        if !self.db_snapshot.is_empty() {
            w.key(&mut first, "db_snapshot");
            w.str(&self.db_snapshot);
        }
        if !self.last_success_utc.is_empty() {
            w.key(&mut first, "last_success_utc");
            w.str(&self.last_success_utc);
        }
        w.b.push(b'}');
    }
}

/// last-backup.json next to the database.
pub fn backup_state_path(db_path: &str) -> String {
    gopath::join2(&gopath::dir(db_path), "last-backup.json")
}

/// Reads last-backup.json, or None.
pub fn load_backup_state(db_path: &str) -> Option<BackupReport> {
    let b = fs::read(gopath::os_path(&backup_state_path(db_path))).ok()?;
    let v = gojson::parse(&b).ok()?;
    let mut r = BackupReport::default();
    let mut d = Dec::new(&b);
    const FIELDS: &[&str] = &[
        "status",
        "message",
        "dest",
        "started_at_utc",
        "finished_at_utc",
        "duration_ms",
        "files_checked",
        "files_copied",
        "bytes_copied",
        "files_failed",
        "shrunk_kept",
        "db_snapshot",
        "last_success_utc",
    ];
    d.object(
        &v,
        "BackupReport",
        "rundb.BackupReport",
        FIELDS,
        |d, f, v| match f {
            "status" => d.string(v, &mut r.status),
            "message" => d.string(v, &mut r.message),
            "dest" => d.string(v, &mut r.dest),
            "started_at_utc" => d.string(v, &mut r.started_at_utc),
            "finished_at_utc" => d.string(v, &mut r.finished_at_utc),
            "duration_ms" => d.i64(v, &mut r.duration_ms, "int64"),
            "files_checked" => d.i64(v, &mut r.files_checked, "int"),
            "files_copied" => d.i64(v, &mut r.files_copied, "int"),
            "bytes_copied" => d.i64(v, &mut r.bytes_copied, "int64"),
            "files_failed" => d.i64(v, &mut r.files_failed, "int"),
            "shrunk_kept" => d.i64(v, &mut r.shrunk_kept, "int"),
            "db_snapshot" => d.string(v, &mut r.db_snapshot),
            _ => d.string(v, &mut r.last_success_utc),
        },
    );
    d.finish().ok()?;
    Some(r)
}

fn utc_layout(t: SystemTime) -> String {
    DateTime::<Utc>::from(t)
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// Mirrors the recordings and stat records to opts.dest and takes a daily database
/// snapshot. An unreachable destination is a quiet "unreachable" result, not an error: the
/// next run catches up because the copy is incremental.
pub fn backup(opts: &BackupOptions, warn: &mut dyn FnMut(String)) -> BackupReport {
    let now = opts.now.unwrap_or(SystemTime::now);
    let start = now();
    let started = Instant::now();
    let mut rep = BackupReport {
        dest: opts.dest.clone(),
        started_at_utc: utc_layout(start),
        ..Default::default()
    };
    if let Some(prev) = load_backup_state(&opts.db_path) {
        rep.last_success_utc = prev.last_success_utc;
    }
    let finish = |mut rep: BackupReport| -> BackupReport {
        let end = now();
        rep.finished_at_utc = utc_layout(end);
        rep.duration_ms = if opts.now.is_some() {
            end.duration_since(start)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0)
        } else {
            started.elapsed().as_millis() as i64
        };
        if rep.status == "ok" || rep.status == "partial" {
            rep.last_success_utc = rep.finished_at_utc.clone();
        }
        if !opts.db_path.is_empty() {
            let mut w = W::new(true);
            rep.write_json(&mut w);
            let mut b = gojson::indent(&w.b, "  ");
            b.push(b'\n');
            let _ = write_file_atomic(&backup_state_path(&opts.db_path), &b);
        }
        rep
    };

    if opts.dest.is_empty() {
        rep.status = "disabled".into();
        rep.message = "no backup destination configured".into();
        return finish(rep);
    }
    let timeout = opts
        .reach_timeout
        .filter(|t| !t.is_zero())
        .unwrap_or(Duration::from_secs(15));
    if let Err(e) = probe_reachable(&opts.dest, timeout) {
        rep.status = "unreachable".into();
        rep.message = e;
        return finish(rep);
    }

    if !opts.replays_dir.is_empty() {
        mirror_tree(
            &opts.replays_dir,
            &gopath::join2(&opts.dest, "replays"),
            None,
            &mut rep,
            warn,
        );
    }
    if !opts.spirelens_runs_dir.is_empty() {
        let only_json = |rel: &str| {
            !rel.contains(['\\', '/']) && gopath::ext(rel).eq_ignore_ascii_case(".json")
        };
        mirror_tree(
            &opts.spirelens_runs_dir,
            &gopath::join2(&opts.dest, "runs"),
            Some(&only_json),
            &mut rep,
            warn,
        );
    }
    if let Some(db) = opts.db
        && !opts.db_path.is_empty()
    {
        let keep = if opts.keep_db_snapshots == 0 {
            5
        } else {
            opts.keep_db_snapshots
        };
        match snapshot_db(
            db,
            &opts.db_path,
            &gopath::join2(&opts.dest, "db"),
            start,
            keep,
            &mut rep,
        ) {
            Ok(name) => rep.db_snapshot = name,
            Err(e) => {
                rep.files_failed += 1;
                warn(format!("backup: database snapshot failed: {e}"));
            }
        }
    }

    rep.status = "ok".into();
    if rep.files_failed > 0 {
        rep.status = "partial".into();
        rep.message = format!(
            "{} file(s) failed; they are retried next time",
            rep.files_failed
        );
    }
    finish(rep)
}

/// Creates the destination root (MkdirAll on a UNC path also proves the share answers),
/// bounded by timeout.
fn probe_reachable(dest: &str, timeout: Duration) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    let d = dest.to_string();
    std::thread::spawn(move || {
        let _ = tx.send(mkdir_all(&d));
    });
    match rx.recv_timeout(timeout) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(format!("backup destination unreachable: {e}")),
        Err(_) => Err(format!(
            "backup destination unreachable: no answer from {dest} within {}",
            gotime::duration_string(timeout.as_nanos() as i64)
        )),
    }
}

/// Whether a recording file only ever grows while it is written (events.jsonl, the open
/// decision segment). If such a file is smaller locally than at the destination, the local
/// copy was damaged or replaced: the destination keeps its copy and the local one lands
/// beside it.
fn append_only(rel: &str) -> bool {
    let base = gopath::base(rel);
    base == "events.jsonl" || base.ends_with(".jsonl")
}

/// The incremental test: equal size and an mtime within 2 s (SMB and the NAS file system may
/// round timestamps).
fn same_file(src: (i64, i64), dst: (i64, i64)) -> bool {
    if src.0 != dst.0 {
        return false;
    }
    let d = src.1 - dst.1;
    (-2_000_000_000..=2_000_000_000).contains(&d)
}

fn mirror_tree(
    src_root: &str,
    dst_root: &str,
    include: Option<&dyn Fn(&str) -> bool>,
    rep: &mut BackupReport,
    warn: &mut dyn FnMut(String),
) {
    // filepath.WalkDir: the root first (its Lstat error reported once), then each folder's
    // sorted entries, a folder that can't be listed reported and skipped.
    let root_meta = match fs::symlink_metadata(gopath::os_path(src_root)) {
        Ok(m) => m,
        Err(e) => {
            let op = if cfg!(windows) {
                "GetFileAttributesEx"
            } else {
                "lstat"
            };
            warn(format!(
                "backup: cannot read {src_root}: {}",
                path_err(op, src_root, &e)
            ));
            return;
        }
    };
    if !root_meta.is_dir() {
        visit_file(src_root, src_root, &root_meta, dst_root, include, rep, warn);
        return;
    }
    walk(src_root, src_root, dst_root, include, rep, warn);
}

fn walk(
    src_root: &str,
    dir: &str,
    dst_root: &str,
    include: Option<&dyn Fn(&str) -> bool>,
    rep: &mut BackupReport,
    warn: &mut dyn FnMut(String),
) -> bool {
    let entries = match super::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            warn(format!(
                "backup: cannot read {dir}: {}",
                super::read_dir_err(dir, &e)
            ));
            return true;
        }
    };
    for ent in entries {
        let path = gopath::join2(dir, &ent.name);
        if ent.is_dir {
            walk(src_root, &path, dst_root, include, rep, warn);
            continue;
        }
        let Ok(meta) = ent.entry.metadata() else {
            continue;
        }; // vanished between listing and stat
        visit_file(src_root, &path, &meta, dst_root, include, rep, warn);
    }
    true
}

/// filepath.Rel for a path the walk built under root.
fn rel_path(root: &str, path: &str) -> String {
    let root = gopath::clean(root);
    let path = gopath::clean(path);
    if path == root {
        return ".".to_string();
    }
    let rest = path.strip_prefix(&root).unwrap_or(&path);
    rest.trim_start_matches(|c: char| c.is_ascii() && gopath::is_sep(c as u8))
        .to_string()
}

fn visit_file(
    src_root: &str,
    path: &str,
    meta: &fs::Metadata,
    dst_root: &str,
    include: Option<&dyn Fn(&str) -> bool>,
    rep: &mut BackupReport,
    warn: &mut dyn FnMut(String),
) {
    let rel = rel_path(src_root, path);
    // In-flight writer temp files (the recorder's atomic writes, gzip closes) are not data.
    if rel.ends_with(".tmp") || include.is_some_and(|f| !f(&rel)) {
        return;
    }
    rep.files_checked += 1;
    let src = size_mtime(meta);
    let dst = gopath::join2(dst_root, &rel);
    let mut target = dst.clone();
    if let Ok(dm) = fs::metadata(gopath::os_path(&dst)) {
        let d = size_mtime(&dm);
        if same_file(src, d) {
            return;
        }
        if append_only(&rel) && src.0 < d.0 {
            rep.shrunk_kept += 1;
            let stamp = DateTime::<Utc>::from(system_time(src.1)).format("%Y%m%dT%H%M%SZ");
            target = format!("{dst}.local-{stamp}");
            if let Ok(tm) = fs::metadata(gopath::os_path(&target))
                && same_file(src, size_mtime(&tm))
            {
                return;
            }
            warn(format!(
                "backup: {rel} is smaller locally than on the backup; kept the backup copy, saved the local one as {}",
                gopath::base(&target)
            ));
        }
    }
    match copy_file_atomic(path, &target, src.1) {
        Ok(n) => {
            rep.files_copied += 1;
            rep.bytes_copied += n;
        }
        Err(e) => {
            rep.files_failed += 1;
            warn(format!("backup: {rel}: {e}"));
        }
    }
}

/// Copies src to dst through dst.partial-<pid> and a rename, then stamps dst with src's
/// mtime so the next run sees it as unchanged.
fn copy_file_atomic(src: &str, dst: &str, mtime_ns: i64) -> Result<i64, String> {
    let mut input = fs::File::open(gopath::os_path(src)).map_err(|e| path_err("open", src, &e))?;
    mkdir_all(&gopath::dir(dst))?;
    let tmp = format!("{dst}.partial-{}", std::process::id());
    let result = (|| -> Result<i64, String> {
        let mut out =
            fs::File::create(gopath::os_path(&tmp)).map_err(|e| path_err("open", &tmp, &e))?;
        let n = std::io::copy(&mut input, &mut out).map_err(|e| super::os_text(&e))? as i64;
        out.sync_all().map_err(|e| path_err("sync", &tmp, &e))?;
        let t = system_time(mtime_ns);
        out.set_times(fs::FileTimes::new().set_accessed(t).set_modified(t))
            .map_err(|e| path_err("chtimes", &tmp, &e))?;
        drop(out);
        rename_retry(&tmp, dst)?;
        Ok(n)
    })();
    if result.is_err() {
        let _ = fs::remove_file(gopath::os_path(&tmp));
    }
    result
}

fn rename_retry(from: &str, to: &str) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..5 {
        match fs::rename(gopath::os_path(from), gopath::os_path(to)) {
            Ok(()) => return Ok(()),
            Err(e) => last = format!("rename {from} {to}: {}", super::os_text(&e)),
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(last)
}

/// spirelens-YYYY-MM-DD.db.gz.
fn is_snapshot_name(name: &str) -> bool {
    let b = name.as_bytes();
    name.len() == "spirelens-2026-01-01.db.gz".len()
        && name.starts_with("spirelens-")
        && name.ends_with(".db.gz")
        && b[10..14].iter().all(u8::is_ascii_digit)
        && b[14] == b'-'
        && b[15..17].iter().all(u8::is_ascii_digit)
        && b[17] == b'-'
        && b[18..20].iter().all(u8::is_ascii_digit)
}

/// Writes <dst_dir>\spirelens-<local date>.db.gz at most once per day: VACUUM INTO a local
/// temp file (a consistent copy even while the game imports), gzip it to the destination
/// through a temp name, then keep only the newest `keep` dated snapshots there. The
/// database is rebuildable from the recordings and history files, so this is a convenience
/// copy.
fn snapshot_db(
    db: &Connection,
    db_path: &str,
    dst_dir: &str,
    now: SystemTime,
    keep: usize,
    rep: &mut BackupReport,
) -> Result<String, String> {
    let name = format!(
        "spirelens-{}.db.gz",
        DateTime::<Local>::from(now).format("%Y-%m-%d")
    );
    let dst = gopath::join2(dst_dir, &name);
    rep.files_checked += 1;
    if fs::metadata(gopath::os_path(&dst)).is_ok() {
        return Ok(String::new()); // already have today's
    }
    mkdir_all(dst_dir)?;
    let local = format!("{db_path}.backup-tmp");
    let _ = fs::remove_file(gopath::os_path(&local));
    struct Remove(String);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = fs::remove_file(gopath::os_path(&self.0));
        }
    }
    let _cleanup = Remove(local.clone());
    db.execute("VACUUM INTO ?", [&local])
        .map_err(|e| format!("vacuum into: {}", super::sql_error_text(&e)))?;
    let mut input =
        fs::File::open(gopath::os_path(&local)).map_err(|e| path_err("open", &local, &e))?;
    let tmp = format!("{dst}.partial-{}", std::process::id());
    let result = (|| -> Result<(), String> {
        let out =
            fs::File::create(gopath::os_path(&tmp)).map_err(|e| path_err("open", &tmp, &e))?;
        let mut zw = flate2::GzBuilder::new()
            .operating_system(255)
            .write(out, flate2::Compression::fast());
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            let n = input.read(&mut buf).map_err(|e| super::os_text(&e))?;
            if n == 0 {
                break;
            }
            zw.write_all(&buf[..n]).map_err(|e| super::os_text(&e))?;
        }
        let out = zw.finish().map_err(|e| super::os_text(&e))?;
        out.sync_all().map_err(|e| path_err("sync", &tmp, &e))?;
        drop(out);
        rename_retry(&tmp, &dst)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(gopath::os_path(&tmp));
        return Err(e);
    }
    if let Ok(m) = fs::metadata(gopath::os_path(&dst)) {
        rep.files_copied += 1;
        rep.bytes_copied += m.len() as i64;
    }
    prune_db_snapshots(dst_dir, keep);
    Ok(name)
}

/// Deletes dated snapshots beyond the newest `keep`. It only ever touches files named
/// spirelens-YYYY-MM-DD.db.gz in the db folder.
pub fn prune_db_snapshots(dir: &str, keep: usize) {
    let Ok(entries) = gopath::read_dir(dir) else {
        return;
    };
    let mut dated: Vec<String> = entries
        .into_iter()
        .filter(|e| !e.is_dir && is_snapshot_name(&e.name))
        .map(|e| e.name)
        .collect();
    dated.sort(); // ISO dates sort chronologically
    let n = dated.len().saturating_sub(keep);
    for name in &dated[..n] {
        let _ = fs::remove_file(gopath::os_path(&gopath::join2(dir, name)));
    }
}

/// Writes a small local file through a temp name.
fn write_file_atomic(path: &str, b: &[u8]) -> std::io::Result<()> {
    let tmp = format!("{path}.tmp");
    fs::write(gopath::os_path(&tmp), b)?;
    fs::rename(gopath::os_path(&tmp), gopath::os_path(path))
}

/// Go's %.1f.
fn fixed1(f: f64) -> String {
    format!("{f:.1}")
}

/// The one-line summary printed to the log.
pub fn format_backup_report(r: &BackupReport) -> String {
    match r.status.as_str() {
        "disabled" => return "backup: disabled (backup_to is empty)".to_string(),
        "unreachable" => return format!("backup skipped: NAS unreachable ({})", r.message),
        _ => {}
    }
    let took = gotime::duration_string(gotime::round(r.duration_ms * gotime::MS, 100 * gotime::MS));
    let mut s = format!(
        "backup {}: {} of {} files copied ({} MB) to {} in {}",
        r.status,
        r.files_copied,
        r.files_checked,
        fixed1(r.bytes_copied as f64 / (1u64 << 20) as f64),
        r.dest,
        took
    );
    if !r.db_snapshot.is_empty() {
        s.push_str(&format!("; database snapshot {}", r.db_snapshot));
    }
    if r.shrunk_kept > 0 {
        s.push_str(&format!(
            "; {} shrunk file(s) kept beside the backup copy",
            r.shrunk_kept
        ));
    }
    if !r.message.is_empty() {
        s.push_str(&format!(" ({})", r.message));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write_at(path: &Path, content: &str, mtime: SystemTime) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
        let f = fs::File::options().write(true).open(path).unwrap();
        f.set_times(fs::FileTimes::new().set_accessed(mtime).set_modified(mtime))
            .unwrap();
    }

    fn s(p: &Path) -> String {
        p.to_str().unwrap().to_string()
    }

    #[test]
    fn resolve_backup_to_flag_then_config_then_default() {
        let nas = Config {
            backup_to: Some(r"\\nas\x".into()),
        };
        let empty = Config {
            backup_to: Some(String::new()),
        };
        assert_eq!(
            resolve_backup_to(None, &Config::default()),
            DEFAULT_BACKUP_TO
        );
        assert_eq!(resolve_backup_to(None, &nas), r"\\nas\x");
        assert_eq!(
            resolve_backup_to(None, &empty),
            "",
            "empty config must disable"
        );
        assert_eq!(
            resolve_backup_to(Some(r"D:\elsewhere"), &nas),
            r"D:\elsewhere"
        );
        assert_eq!(
            resolve_backup_to(Some(""), &nas),
            "",
            "empty flag must disable"
        );
    }

    #[test]
    fn backup_incremental_never_deletes_and_keeps_shrunk_copies() {
        let root = tempfile::tempdir().unwrap();
        let replays = root.path().join("replays");
        let runs = root.path().join("runs");
        let dest = root.path().join("nas");
        let db_path = root.path().join("spirelens.db");
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_791_878_400); // 2026-10-16 10:00 UTC

        write_at(
            &replays.join("100").join("header.json"),
            r#"{"outcome":"in_progress"}"#,
            t0,
        );
        write_at(
            &replays.join("100").join("events.jsonl"),
            "{\"seq\":1}\n",
            t0,
        );
        write_at(
            &replays.join("100").join("snapshots").join("0000.json.gz"),
            "gz",
            t0,
        );
        write_at(
            &replays
                .join("100")
                .join("snapshots")
                .join("0001.json.gz.tmp"),
            "in flight",
            t0,
        );
        write_at(&runs.join("abc.json"), r#"{"run_id":"abc"}"#, t0);
        write_at(&runs.join("abc.json.repair.bak"), "not a record", t0);

        let opts = BackupOptions {
            dest: s(&dest),
            replays_dir: s(&replays),
            spirelens_runs_dir: s(&runs),
            db_path: s(&db_path),
            ..Default::default()
        };
        let mut quiet = |_: String| {};
        let r = backup(&opts, &mut quiet);
        assert!(
            r.status == "ok" && r.files_copied == 4,
            "first backup: {r:?}"
        );
        assert!(
            !dest.join("replays/100/snapshots/0001.json.gz.tmp").exists(),
            "an in-flight .tmp file was copied"
        );
        assert!(
            !dest.join("runs/abc.json.repair.bak").exists(),
            "a non-record file in runs was copied"
        );

        let r = backup(&opts, &mut quiet);
        assert!(
            r.files_copied == 0 && r.files_checked == 4,
            "second backup: {r:?}"
        );

        let t1 = t0 + Duration::from_secs(60);
        write_at(
            &replays.join("100").join("events.jsonl"),
            "{\"seq\":1}\n{\"seq\":2}\n",
            t1,
        );
        fs::remove_file(replays.join("100/snapshots/0000.json.gz")).unwrap();
        write_at(
            &replays.join("100").join("header.json"),
            r#"{"outcome":"win"}"#,
            t1,
        ); // rewritten smaller: not append-only
        let r = backup(&opts, &mut quiet);
        assert!(
            r.files_copied == 2 && r.shrunk_kept == 0,
            "third backup: {r:?}"
        );
        assert!(
            fs::read_to_string(dest.join("replays/100/events.jsonl"))
                .unwrap()
                .contains("\"seq\":2")
        );
        assert_eq!(
            fs::read_to_string(dest.join("replays/100/header.json")).unwrap(),
            r#"{"outcome":"win"}"#
        );
        assert!(
            dest.join("replays/100/snapshots/0000.json.gz").exists(),
            "a local delete propagated to the backup"
        );

        let t2 = t1 + Duration::from_secs(60);
        write_at(&replays.join("100").join("events.jsonl"), "{\"se", t2); // damaged: shorter than the backup
        let r = backup(&opts, &mut quiet);
        assert_eq!(r.shrunk_kept, 1, "shrunk file: {r:?}");
        assert!(
            fs::read_to_string(dest.join("replays/100/events.jsonl"))
                .unwrap()
                .contains("\"seq\":2"),
            "backup copy of an append-only file was overwritten by a shorter one"
        );
        let kept: Vec<_> = fs::read_dir(dest.join("replays/100"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("events.jsonl.local-")
            })
            .collect();
        assert_eq!(
            kept.len(),
            1,
            "local copy of the shrunk file not kept beside it"
        );

        fn no_partial(p: &Path) {
            for e in fs::read_dir(p).unwrap().flatten() {
                assert!(
                    !e.file_name().to_string_lossy().contains(".partial-"),
                    "partial file left: {:?}",
                    e.path()
                );
                if e.file_type().unwrap().is_dir() {
                    no_partial(&e.path());
                }
            }
        }
        no_partial(&dest);
        let st = load_backup_state(&s(&db_path)).expect("last-backup.json not written");
        assert!(!st.last_success_utc.is_empty());
    }

    #[test]
    fn backup_unreachable_and_disabled_are_quiet() {
        let root = tempfile::tempdir().unwrap();
        let blocker = root.path().join("file");
        write_at(&blocker, "x", SystemTime::now());
        let db_path = s(&root.path().join("spirelens.db"));
        let mut quiet = |_: String| {};
        let r = backup(
            &BackupOptions {
                dest: s(&blocker.join("under-a-file")),
                db_path: db_path.clone(),
                ..Default::default()
            },
            &mut quiet,
        );
        assert!(
            r.status == "unreachable" && format_backup_report(&r).contains("NAS unreachable"),
            "unreachable: {r:?}"
        );
        let r = backup(
            &BackupOptions {
                dest: String::new(),
                db_path,
                ..Default::default()
            },
            &mut quiet,
        );
        assert_eq!(r.status, "disabled");
    }

    #[test]
    fn prune_db_snapshots_keeps_newest_and_only_touches_dated_files() {
        let dir = tempfile::tempdir().unwrap();
        for n in [
            "spirelens-2026-10-10.db.gz",
            "spirelens-2026-10-11.db.gz",
            "spirelens-2026-10-12.db.gz",
            "spirelens-2026-10-13.db.gz",
            "notes.txt",
        ] {
            write_at(&dir.path().join(n), "x", SystemTime::now());
        }
        prune_db_snapshots(&s(dir.path()), 2);
        let mut names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names.join(","),
            "notes.txt,spirelens-2026-10-12.db.gz,spirelens-2026-10-13.db.gz"
        );
    }

    #[test]
    fn report_lines_read_as_go_wrote_them() {
        let r = BackupReport {
            status: "ok".into(),
            dest: DEFAULT_BACKUP_TO.into(),
            files_checked: 12,
            files_copied: 3,
            bytes_copied: 3 * 1024 * 1024 + 52429,
            duration_ms: 1249,
            db_snapshot: "spirelens-2026-12-03.db.gz".into(),
            ..Default::default()
        };
        assert_eq!(
            format_backup_report(&r),
            format!(
                "backup ok: 3 of 12 files copied (3.1 MB) to {DEFAULT_BACKUP_TO} in 1.2s; database snapshot spirelens-2026-12-03.db.gz"
            )
        );
    }
}
