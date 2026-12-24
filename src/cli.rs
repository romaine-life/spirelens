//! The commands:
//!
//! ```text
//! spirelens-db ingest [--db path] [--replays dir] [--history dir]... [--spirelens-runs dir] [--force]
//! spirelens-db stats [--db path]
//! spirelens-db export-decisions --out file.jsonl [--db path] [--drop-hidden] [--include-abandoned] [--finished-only] [--kinds a,b]
//! spirelens-db backup [--db path] [--backup-to dir] [--no-db-snapshot] [--log file]
//! spirelens-db serve [--addr 127.0.0.1:8737] [--db path] [--game-dir dir] [--no-ingest]
//! spirelens-db version
//! ```

use std::ffi::OsString;
use std::io::Write;

use crate::goflag::FlagSet;
use crate::gojson::go_quote;
use crate::gopath;
use crate::gotime;
use crate::rundb::{self, Error, backup, ingest, stats};
use crate::tabwriter::{ALIGN_RIGHT, TabWriter};

/// The release the release suite stamped (VERSION), and where and when it built it.
const VERSION: Option<&str> = option_env!("VERSION");
const BUILD_REPO: Option<&str> = option_env!("GITHUB_REPOSITORY");
const BUILD_SERVER: Option<&str> = option_env!("GITHUB_SERVER_URL");
const BUILD_TIME: Option<&str> = option_env!("BUILD_TIME");

fn out(s: &str) {
    let _ = std::io::stdout().write_all(s.as_bytes());
}

fn err_out(s: &str) {
    let _ = std::io::stderr().write_all(s.as_bytes());
}

pub fn run(args: Vec<OsString>) -> i32 {
    let args: Vec<String> = args
        .into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if args.is_empty() {
        err_out(&usage());
        return 2;
    }
    let rest = &args[1..];
    let result = match args[0].as_str() {
        "ingest" => run_ingest(rest),
        "stats" => run_stats(rest),
        "export-decisions" => run_export(rest),
        "serve" => crate::runweb::run_serve(rest),
        "backup" => run_backup(rest),
        "version" | "--version" => {
            out(&version_text(
                VERSION,
                BUILD_REPO,
                BUILD_SERVER,
                BUILD_TIME.and_then(build_time),
            ));
            return 0;
        }
        "-h" | "--help" | "help" => {
            out(&usage());
            return 0;
        }
        other => {
            err_out(&format!(
                "spirelens-db: unknown command {}\n\n",
                go_quote(other)
            ));
            err_out(&usage());
            return 2;
        }
    };
    match result {
        Ok(()) => 0,
        Err(Exit::Code(c)) => c,
        Err(Exit::Fail(e)) => {
            err_out(&format!("spirelens-db: {e}\n"));
            1
        }
    }
}

/// How a command ended other than well: a flag error's exit code, or an error printed as
/// "spirelens-db: <error>" with exit code 1.
pub enum Exit {
    Code(i32),
    Fail(String),
}

impl From<Error> for Exit {
    fn from(e: Error) -> Exit {
        Exit::Fail(e.0)
    }
}

impl From<String> for Exit {
    fn from(e: String) -> Exit {
        Exit::Fail(e)
    }
}

fn usage() -> String {
    format!(
        r#"usage: spirelens-db <command> [flags]

commands:
  ingest             read recordings, game run history and SpireLens run records into the database
  stats              print headline queries
  export-decisions   write canonical decision records as JSONL training data
  serve              local web page to filter runs and build replay playlists (localhost only)
  backup             copy recordings, stat records and a daily database snapshot to the NAS
  version            print the release this build is

defaults (from the game's data folder):
  --db              {}
  --replays         {}
  --spirelens-runs  {}
  --history         every steam\<id>\[modded\]profileN\saves\history

run "spirelens-db <command> -h" for a command's flags.
"#,
        rundb::default_db_path(),
        rundb::default_replays_dir(),
        rundb::default_spirelens_runs_dir()
    )
}

/// BUILD_TIME (Unix seconds) as Go's build stamp wrote the time: UTC with milliseconds.
fn build_time(unix: &str) -> Option<String> {
    let secs: i64 = unix.trim().parse().ok()?;
    let t = chrono::DateTime::from_timestamp(secs, 0)?;
    Some(t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

pub fn version_text(
    version: Option<&str>,
    repo: Option<&str>,
    server: Option<&str>,
    built: Option<String>,
) -> String {
    let version = version.unwrap_or("");
    if version.is_empty() {
        return "spirelens-db development build, not from CI\n".to_string();
    }
    let mut s = format!("spirelens-db {version}\n");
    if let Some(r) = repo.filter(|r| !r.is_empty()) {
        s.push_str(&format!("repo   {}/{r}\n", server.unwrap_or("")));
    }
    if let Some(t) = built.filter(|t| !t.is_empty()) {
        s.push_str(&format!("built  {t}\n"));
    }
    s
}

// ------------------------------------------------------------------ log

/// --log's file: the command's events in the estate's log line (AHT-204), appended and
/// moved to .old past 1 MiB, so every background run's import and backup stay searchable.
/// With no --log, the events go nowhere and the console keeps its human report.
pub struct Log(Option<logline::Logger>);

impl Log {
    pub fn info(&self, msg: &str, kv: &[(&str, String)]) {
        self.log(logline::Level::Info, msg, kv);
    }

    pub fn warn(&self, msg: &str, kv: &[(&str, String)]) {
        self.log(logline::Level::Warn, msg, kv);
    }

    pub fn error(&self, msg: &str, kv: &[(&str, String)]) {
        self.log(logline::Level::Error, msg, kv);
    }

    pub fn log(&self, level: logline::Level, msg: &str, kv: &[(&str, String)]) {
        if let Some(l) = &self.0 {
            let fields: Vec<(&str, &dyn std::fmt::Display)> = kv
                .iter()
                .map(|(k, v)| (*k, v as &dyn std::fmt::Display))
                .collect();
            l.log(level, msg, &fields);
        }
    }
}

fn open_log(path: &str, command: &str) -> Result<Log, Exit> {
    if path.is_empty() {
        return Ok(Log(None));
    }
    rundb::mkdir_all(&gopath::dir(path))?;
    let log = Log(Some(logline::Logger::open_file(gopath::os_path(path))));
    log.info(&format!("{command} started"), &[]);
    Ok(log)
}

/// Records how the command ended: "<command> failed" with its error, or "<command>
/// finished". A panic is logged, then still ends the program.
fn logged(log: &Log, command: &str, f: impl FnOnce() -> Result<(), Exit>) -> Result<(), Exit> {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    match res {
        Ok(r) => {
            match &r {
                Err(Exit::Fail(e)) => log.error(
                    &format!("{command} failed"),
                    &[("error", logline::redact(e))],
                ),
                Err(Exit::Code(_)) => {}
                Ok(()) => log.info(&format!("{command} finished"), &[]),
            }
            r
        }
        Err(p) => {
            let value = p
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            log.error(
                "panic",
                &[
                    ("value", value),
                    (
                        "stack",
                        std::backtrace::Backtrace::force_capture().to_string(),
                    ),
                ],
            );
            std::panic::resume_unwind(p)
        }
    }
}

/// One of ingest's or backup's warnings, on the console and in the log; --quiet leaves both
/// out. Its text names files and their errors.
fn warning(log: &Log, quiet: bool, text: &str) {
    if quiet {
        return;
    }
    err_out(&format!("warning: {text}\n"));
    log.warn("warning", &[("detail", logline::redact(text))]);
}

fn backup_to_usage() -> String {
    format!(
        r#"backup destination (default: backup_to in spirelens-db.json, else {}; "" disables)"#,
        backup::DEFAULT_BACKUP_TO
    )
}

fn parse(fs: &FlagSet, args: &[String]) -> Result<crate::goflag::Values, Exit> {
    fs.parse(args).map_err(Exit::Code)
}

// ------------------------------------------------------------------ ingest

fn run_ingest(args: &[String]) -> Result<(), Exit> {
    let mut fs = FlagSet::new("ingest");
    fs.string("db", &rundb::default_db_path(), "database file");
    fs.string(
        "replays",
        &rundb::default_replays_dir(),
        "SpireLens replays directory (\"\" to skip)",
    );
    fs.string(
        "spirelens-runs",
        &rundb::default_spirelens_runs_dir(),
        "SpireLens runs directory (\"\" to skip)",
    );
    fs.list(
        "history",
        "game saves\\history directory (repeatable; default: every profile found)",
    );
    fs.boolean("no-history", "skip the game's run history files");
    fs.boolean("force", "re-ingest every source even if unchanged");
    fs.boolean("quiet", "do not print per-file warnings");
    fs.string("log", "", "append the import's events to this log file, in the estate's log line; used by SpireLens's background import");
    fs.boolean("no-backup", "do not back up to the NAS after ingesting");
    fs.opt("backup-to", &backup_to_usage());
    let v = parse(&fs, args)?;
    let log = open_log(&v.str("log"), "ingest")?;
    logged(&log, "ingest", || ingest_body(&v, &log))
}

fn ingest_body(v: &crate::goflag::Values, log: &Log) -> Result<(), Exit> {
    let db_path = v.str("db");
    let quiet = v.bool("quiet");
    let mut history_dirs = v.list("history");
    if history_dirs.is_empty() && !v.bool("no-history") {
        history_dirs = rundb::default_history_dirs();
    }
    if v.bool("no-history") {
        history_dirs.clear();
    }
    rundb::mkdir_all(&gopath::dir(&db_path))?;
    // One ingest at a time: SpireLens starts one at every run end and Core load, and a user
    // may run one by hand. A second one exits quietly; the next trigger picks up whatever it
    // would have read.
    let Some(_lock) = rundb::acquire_ingest_lock(&db_path)? else {
        out("another spirelens-db ingest is running; nothing to do\n");
        log.info(
            "ingest skipped",
            &[("reason", "another ingest is running".into())],
        );
        return Ok(());
    };
    let db = rundb::open(&db_path)?;
    let opts = ingest::IngestOptions {
        replays_dir: v.str("replays"),
        history_dirs: history_dirs.clone(),
        spirelens_runs_dir: v.str("spirelens-runs"),
        force: v.bool("force"),
    };
    out(&format!("database: {db_path}\n"));
    for d in &history_dirs {
        out(&format!("history:  {d}\n"));
    }
    let mut warnings = 0i64;
    let report = ingest::ingest(&db, &opts, &mut |text| {
        warnings += 1;
        warning(log, quiet, &text);
    })?;

    let mut tw = TabWriter::new(0, 0, 2, b' ', 0);
    tw.write_str("\nsource\tseen\tingested\tunchanged\tfailed\tnotes\n");
    for (name, r) in [
        ("recordings", &report.recordings),
        ("history", &report.history),
        ("spirelens", &report.spirelens),
    ] {
        let notes = format_notes(&r.notes);
        tw.write_str(&format!(
            "{name}\t{}\t{}\t{}\t{}\t{notes}\n",
            r.seen, r.ingested, r.unchanged, r.failed
        ));
        log.info(
            "source ingested",
            &[
                ("source", name.to_string()),
                ("seen", r.seen.to_string()),
                ("ingested", r.ingested.to_string()),
                ("unchanged", r.unchanged.to_string()),
                ("failed", r.failed.to_string()),
                ("notes", notes),
            ],
        );
    }
    tw.flush();
    let _ = std::io::stdout().write_all(&tw.take());
    let took = gotime::duration_string(gotime::round(report.elapsed, gotime::MS));
    out(&format!(
        "\nruns: {}   warnings: {warnings}   elapsed: {took}\n",
        report.runs
    ));
    log.info(
        "ingest summary",
        &[
            ("runs", report.runs.to_string()),
            ("warnings", warnings.to_string()),
            ("took", took),
        ],
    );

    let counts = stats::table_counts(&db)?;
    out("\ntable rows:\n");
    let mut tw = TabWriter::new(0, 0, 2, b' ', ALIGN_RIGHT);
    for (name, n) in &counts {
        tw.write_str(&format!("  {name}\t{n}\t\n"));
    }
    tw.flush();
    let _ = std::io::stdout().write_all(&tw.take());

    // Back up after every ingest, still under the ingest lock, so the unattended import the
    // game starts at run end and Core load also keeps the NAS copy current. An unreachable
    // NAS is one line, not a failure.
    if v.bool("no-backup") {
        return Ok(());
    }
    out("\n");
    backup_with(
        log,
        Some(&db),
        &db_path,
        v.opt("backup-to").as_deref(),
        &v.str("replays"),
        &v.str("spirelens-runs"),
        true,
        quiet,
    );
    Ok(())
}

fn format_notes(notes: &std::collections::BTreeMap<String, i64>) -> String {
    notes
        .iter()
        .map(|(k, n)| format!("{k}={n}"))
        .collect::<Vec<_>>()
        .join(" ")
}

// ------------------------------------------------------------------ stats, export

fn run_stats(args: &[String]) -> Result<(), Exit> {
    let mut fs = FlagSet::new("stats");
    fs.string("db", &rundb::default_db_path(), "database file");
    let v = parse(&fs, args)?;
    let db_path = v.str("db");
    if let Err(e) = ingest::stat(&db_path) {
        return Err(Exit::Fail(format!(
            "no database at {db_path} (run ingest first): {e}"
        )));
    }
    let db = rundb::open(&db_path)?;
    let mut stdout = std::io::stdout();
    stats::print_stats(&db, &mut stdout)?;
    Ok(())
}

fn run_export(args: &[String]) -> Result<(), Exit> {
    let mut fs = FlagSet::new("export-decisions");
    fs.string("db", &rundb::default_db_path(), "database file");
    fs.string("out", "", "output JSONL file (\"-\" for stdout)");
    fs.boolean(
        "drop-hidden",
        "omit each record's hidden block (information the player could not see)",
    );
    fs.boolean(
        "include-abandoned",
        "also export abandoned-branch records (canonical=false)",
    );
    fs.boolean(
        "finished-only",
        "only runs that ended (win, loss or abandoned)",
    );
    fs.string(
        "kinds",
        "",
        "comma-separated decision kinds to keep (default: all)",
    );
    let v = parse(&fs, args)?;
    let out_path = v.str("out");
    if out_path.is_empty() {
        return Err(Exit::Fail("export-decisions: --out is required".into()));
    }
    let db_path = v.str("db");
    if let Err(e) = ingest::stat(&db_path) {
        return Err(Exit::Fail(format!(
            "no database at {db_path} (run ingest first): {e}"
        )));
    }
    let db = rundb::open(&db_path)?;
    let opts = rundb::export::ExportOptions {
        drop_hidden: v.bool("drop-hidden"),
        include_abandoned: v.bool("include-abandoned"),
        finished_only: v.bool("finished-only"),
        kinds: v
            .str("kinds")
            .split(',')
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(String::from)
            .collect(),
    };
    let n = if out_path == "-" {
        rundb::export::export_decisions(&db, &mut std::io::stdout(), &opts)?
    } else {
        // Go's os.Create refuses a folder as "is a directory" (EISDIR) before Windows does.
        if std::fs::metadata(gopath::os_path(&out_path)).is_ok_and(|m| m.is_dir()) {
            return Err(Exit::Fail(format!("open {out_path}: is a directory")));
        }
        let mut f = std::fs::File::create(gopath::os_path(&out_path))
            .map_err(|e| rundb::path_err("open", &out_path, &e))?;
        rundb::export::export_decisions(&db, &mut f, &opts)?
    };
    err_out(&format!("exported {n} decision records\n"));
    Ok(())
}

// ------------------------------------------------------------------ backup

fn run_backup(args: &[String]) -> Result<(), Exit> {
    let mut fs = FlagSet::new("backup");
    fs.string(
        "db",
        &rundb::default_db_path(),
        "database file (snapshotted, and next to spirelens-db.json)",
    );
    fs.string(
        "replays",
        &rundb::default_replays_dir(),
        "SpireLens replays directory",
    );
    fs.string(
        "spirelens-runs",
        &rundb::default_spirelens_runs_dir(),
        "SpireLens runs directory",
    );
    fs.opt("backup-to", &backup_to_usage());
    fs.boolean("no-db-snapshot", "skip the daily database snapshot");
    fs.boolean("quiet", "do not print per-file warnings");
    fs.string(
        "log",
        "",
        "append the backup's events to this log file, in the estate's log line",
    );
    let v = parse(&fs, args)?;
    let log = open_log(&v.str("log"), "backup")?;
    logged(&log, "backup", || {
        let db_path = v.str("db");
        // Same lock as ingest: a backup never overlaps an ingest (or its backup).
        let Some(_lock) = rundb::acquire_ingest_lock(&db_path)? else {
            out("an ingest or backup is running; nothing to do\n");
            log.info(
                "backup skipped",
                &[("reason", "an ingest or backup is running".into())],
            );
            return Ok(());
        };
        let mut db = None;
        if !v.bool("no-db-snapshot") && std::fs::metadata(gopath::os_path(&db_path)).is_ok() {
            db = Some(rundb::open(&db_path)?);
        }
        let snapshot = db.is_some();
        backup_with(
            &log,
            db.as_ref(),
            &db_path,
            v.opt("backup-to").as_deref(),
            &v.str("replays"),
            &v.str("spirelens-runs"),
            snapshot,
            v.bool("quiet"),
        );
        Ok(())
    })
}

/// Resolves the destination and runs one backup, printing a one-line summary. Unreachable
/// and disabled are not errors.
#[allow(clippy::too_many_arguments)]
fn backup_with(
    log: &Log,
    db: Option<&rusqlite::Connection>,
    db_path: &str,
    flag_dest: Option<&str>,
    replays: &str,
    spirelens_runs: &str,
    snapshot: bool,
    quiet: bool,
) {
    let (cfg, err) = backup::load_config(db_path);
    if let Some(e) = err {
        out(&format!("warning: {e} (using defaults)\n"));
        log.warn(
            "config unreadable; using defaults",
            &[("error", logline::redact(&e))],
        );
    }
    let opts = backup::BackupOptions {
        dest: backup::resolve_backup_to(flag_dest, &cfg),
        replays_dir: replays.to_string(),
        spirelens_runs_dir: spirelens_runs.to_string(),
        db_path: db_path.to_string(),
        db: if snapshot { db } else { None },
        ..Default::default()
    };
    let report = backup::backup(&opts, &mut |text| warning(log, quiet, &text));
    out(&format!("{}\n", backup::format_backup_report(&report)));
    let level = match report.status.as_str() {
        "partial" | "unreachable" | "failed" => logline::Level::Warn,
        _ => logline::Level::Info,
    };
    let took = gotime::duration_string(gotime::round(
        report.duration_ms * gotime::MS,
        100 * gotime::MS,
    ));
    log.log(
        level,
        &format!("backup {}", report.status),
        &[
            ("dest", report.dest.clone()),
            ("copied", report.files_copied.to_string()),
            ("checked", report.files_checked.to_string()),
            ("failed", report.files_failed.to_string()),
            ("bytes", report.bytes_copied.to_string()),
            ("took", took),
            ("snapshot", report.db_snapshot.clone()),
            ("shrunk_kept", report.shrunk_kept.to_string()),
            ("message", logline::redact(&report.message)),
        ],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn print_version() {
        assert!(version_text(None, None, None, None).contains("development build"));
        let s = version_text(
            Some("v0.5.9"),
            Some("romaine-life/spirelens"),
            Some("https://forgejo.romaine.life"),
            Some("2026-11-19T22:00:00.000Z".into()),
        );
        for want in [
            "spirelens-db v0.5.9",
            "https://forgejo.romaine.life/romaine-life/spirelens",
            "2026-11-19T22:00:00.000Z",
        ] {
            assert!(
                s.contains(want),
                "stamped build printed {s:?}, missing {want:?}"
            );
        }
        assert_eq!(
            build_time("1795644000").as_deref(),
            Some("2026-11-25T22:00:00.000Z")
        );
    }
}
