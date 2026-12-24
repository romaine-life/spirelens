//! The run database: a SQLite file derived from SpireLens run recordings, the game's own run
//! history files and SpireLens's per-run stat records (docs/run-database.md).

pub mod backup;
pub mod export;
pub mod history;
pub mod ingest;
pub mod recording;
pub mod runs;
pub mod spirelens;
pub mod stats;

use std::fs;

use rusqlite::types::{ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, OptionalExtension};

use crate::gopath;

// ------------------------------------------------------------------ errors

/// An error as the Go program printed it.
#[derive(Debug, Clone, PartialEq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Error {
        Error(sql_error_text(&e))
    }
}

impl From<String> for Error {
    fn from(s: String) -> Error {
        Error(s)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// The text of a SQLite error as Go's modernc driver wrote it: sqlite3_errstr of the result
/// code, the connection's message when it says more, and the code.
pub fn sql_error_text(e: &rusqlite::Error) -> String {
    match e {
        rusqlite::Error::SqliteFailure(f, msg) => {
            let rc = f.extended_code & 0xff;
            // SAFETY: sqlite3_errstr returns a static, NUL-terminated string for any code.
            let s = unsafe { std::ffi::CStr::from_ptr(rusqlite::ffi::sqlite3_errstr(rc)) }
                .to_string_lossy()
                .into_owned();
            let busy = if rc == rusqlite::ffi::SQLITE_BUSY {
                " (SQLITE_BUSY)"
            } else {
                ""
            };
            match msg {
                Some(m) if *m != s => format!("{s}: {m} ({rc}){busy}"),
                _ => format!("{s} ({rc}){busy}"),
            }
        }
        other => other.to_string(),
    }
}

/// An OS error's own text, as Go's error strings carry it (Rust adds " (os error N)").
pub fn os_text(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.rfind(" (os error ") {
        Some(i) if s.ends_with(')') => s[..i].to_string(),
        _ => s,
    }
}

/// Go's *PathError text: "op path: error".
pub fn path_err(op: &str, path: &str, e: &std::io::Error) -> String {
    format!("{op} {path}: {}", os_text(e))
}

/// Whether an error means the file isn't there (Go's errors.Is(err, os.ErrNotExist)).
pub fn not_exist(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound
}

/// os.MkdirAll, step for step, with Go's error text.
pub fn mkdir_all(path: &str) -> std::result::Result<(), String> {
    match fs::metadata(gopath::os_path(path)) {
        Ok(m) if m.is_dir() => return Ok(()),
        // Go's syscall.ENOTDIR, which on Windows is ERROR_PATH_NOT_FOUND.
        Ok(_) if cfg!(windows) => {
            return Err(format!(
                "mkdir {path}: The system cannot find the path specified."
            ));
        }
        Ok(_) => return Err(format!("mkdir {path}: not a directory")),
        Err(_) => {}
    }
    let b = path.as_bytes();
    let mut i = b.len() as isize - 1;
    while i >= 0 && gopath::is_sep(b[i as usize]) {
        i -= 1;
    }
    while i >= 0 && !gopath::is_sep(b[i as usize]) {
        i -= 1;
    }
    let i = i.max(0) as usize;
    let parent = &path[..i];
    if parent.len() > gopath::volume_name(path).len() {
        mkdir_all(parent)?;
    }
    if let Err(e) = fs::create_dir(gopath::os_path(path)) {
        if fs::symlink_metadata(gopath::os_path(path)).is_ok_and(|m| m.is_dir()) {
            return Ok(());
        }
        return Err(path_err("mkdir", path, &e));
    }
    Ok(())
}

/// os.ReadDir with Go's error for a folder it can't open.
pub fn read_dir(dir: &str) -> std::result::Result<Vec<gopath::Entry>, std::io::Error> {
    open_dir_check(dir)?;
    gopath::read_dir(dir)
}

/// Go opens a folder before listing it; that open's error is the one it reports.
#[cfg(windows)]
pub fn open_dir_check(dir: &str) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(gopath::os_path(dir))
        .map(|_| ())
}

#[cfg(not(windows))]
pub fn open_dir_check(dir: &str) -> std::io::Result<()> {
    fs::File::open(gopath::os_path(dir)).map(|_| ())
}

/// The error text Go gives for os.ReadDir(dir) failing.
pub fn read_dir_err(dir: &str, e: &std::io::Error) -> String {
    path_err("open", dir, e)
}

// ------------------------------------------------------------------ paths

/// Godot's user:// root for the game: %APPDATA%\SlayTheSpire2 on Windows,
/// ~/.local/share/SlayTheSpire2 on Linux.
pub fn game_data_dir() -> String {
    let mut base = std::env::var("APPDATA").unwrap_or_default();
    if base.is_empty() {
        base = user_data_dir(
            std::env::var("XDG_DATA_HOME").ok(),
            std::env::var("HOME").ok(),
        )
        .unwrap_or_default();
    }
    gopath::join(&[&base, "SlayTheSpire2"])
}

/// Where Godot keeps user data off Windows: $XDG_DATA_HOME when it is an absolute path, else
/// ~/.local/share. Not the config folder: the game never writes there.
fn user_data_dir(xdg_data_home: Option<String>, home: Option<String>) -> Option<String> {
    if cfg!(windows) {
        return None; // %AppData%, which was just read and is empty
    }
    if let Some(x) = xdg_data_home.filter(|x| x.starts_with('/')) {
        return Some(x);
    }
    home.filter(|h| !h.is_empty())
        .map(|h| format!("{h}/.local/share"))
}

#[cfg(all(test, not(windows)))]
mod data_dir_tests {
    use super::user_data_dir;

    #[test]
    fn game_data_is_where_godot_writes_it() {
        let s = |v: &str| Some(v.to_string());
        assert_eq!(user_data_dir(None, s("/home/n")), s("/home/n/.local/share"));
        assert_eq!(user_data_dir(s("/data"), s("/home/n")), s("/data"));
        assert_eq!(
            user_data_dir(s("relative"), s("/home/n")),
            s("/home/n/.local/share")
        );
        assert_eq!(user_data_dir(s(""), None), None);
    }
}

/// DefaultDBPath is %APPDATA%\SlayTheSpire2\SpireLens\spirelens.db.
pub fn default_db_path() -> String {
    gopath::join(&[&game_data_dir(), "SpireLens", "spirelens.db"])
}

/// DefaultReplaysDir is SpireLens's run-recording root.
pub fn default_replays_dir() -> String {
    gopath::join(&[&game_data_dir(), "SpireLens", "replays"])
}

/// DefaultSpireLensRunsDir is SpireLens's per-run stat records directory.
pub fn default_spirelens_runs_dir() -> String {
    gopath::join(&[&game_data_dir(), "SpireLens", "runs"])
}

/// DefaultPlaylistsDir is where replay playlists shared with the game live.
pub fn default_playlists_dir() -> String {
    gopath::join(&[&game_data_dir(), "SpireLens", "playlists"])
}

/// DefaultHistoryDirs finds every saves\history directory the game keeps:
/// steam\<steamid>\profileN\saves\history and the modded-profile copies under
/// steam\<steamid>\modded\profileN\saves\history.
pub fn default_history_dirs() -> Vec<String> {
    let root = gopath::join(&[&game_data_dir(), "steam"]);
    let mut dirs = Vec::new();
    for pattern in [
        gopath::join(&[&root, "*", "profile*", "saves", "history"]),
        gopath::join(&[&root, "*", "modded", "profile*", "saves", "history"]),
    ] {
        for m in gopath::glob(&pattern) {
            if fs::metadata(gopath::os_path(&m)).is_ok_and(|i| i.is_dir()) {
                dirs.push(m);
            }
        }
    }
    dirs.sort();
    dirs
}

// ------------------------------------------------------------------ ingest lock

/// The exclusive, non-blocking OS lock on <dbPath>.ingest.lock that keeps two ingests from
/// running at once (SpireLens launches one at every run end and Core load). None when
/// another process holds it; the OS drops it when the process exits, so a crash never leaves
/// a stale lock. Dropping the guard releases it.
pub struct IngestLock {
    file: fs::File,
}

impl Drop for IngestLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

pub fn acquire_ingest_lock(db_path: &str) -> std::result::Result<Option<IngestLock>, String> {
    let path = format!("{db_path}.ingest.lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(gopath::os_path(&path))
        .map_err(|e| format!("open ingest lock {path}: {}", path_err("open", &path, &e)))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(IngestLock { file })),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(format!("lock {path}: {}", os_text(&e))),
    }
}

// ------------------------------------------------------------------ schema

struct Migration {
    version: i64,
    description: &'static str,
    sql: &'static str,
    /// A VACUUM after the migration commits, for steps that free a lot of space.
    vacuum: bool,
}

/// Additive schema steps, append-only: never edit or reorder a shipped one.
const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        description: "initial run database",
        sql: include_str!("schema_v1.sql"),
        vacuum: false,
    },
    Migration {
        version: 2,
        description: "drop per-aggregate raw_json (duplicates spirelens_runs.raw_json)",
        sql: include_str!("schema_v2.sql"),
        vacuum: true,
    },
    Migration {
        version: 3,
        description: "taken-over tag on recordings and stats runs",
        sql: include_str!("schema_v3.sql"),
        vacuum: false,
    },
];

/// The schema version a fully migrated database has.
pub fn latest_schema_version() -> i64 {
    MIGRATIONS[MIGRATIONS.len() - 1].version
}

/// Opens (creating if needed) the database at path and applies any pending migrations.
pub fn open(path: &str) -> Result<Connection> {
    let db = Connection::open(gopath::os_path(path))
        .map_err(|e| Error(format!("open {path}: {}", sql_error_text(&e))))?;
    let pragmas = (|| -> rusqlite::Result<()> {
        db.query_row("PRAGMA journal_mode(WAL)", [], |_| Ok(()))?;
        db.execute_batch(
            "PRAGMA busy_timeout(10000); PRAGMA synchronous(NORMAL); PRAGMA foreign_keys(ON);",
        )
    })();
    pragmas.map_err(|e| Error(format!("open {path}: {}", sql_error_text(&e))))?;
    migrate(&db)?;
    Ok(db)
}

fn current_version(db: &Connection) -> rusqlite::Result<i64> {
    let exists: i64 = db.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'schema_version'",
        [],
        |r| r.get(0),
    )?;
    if exists == 0 {
        return Ok(0);
    }
    let v: Option<i64> =
        db.query_row("SELECT max(version) FROM schema_version", [], |r| r.get(0))?;
    Ok(v.unwrap_or(0))
}

fn migrate(db: &Connection) -> Result<()> {
    let have = current_version(db)
        .map_err(|e| Error(format!("read schema version: {}", sql_error_text(&e))))?;
    if have > latest_schema_version() {
        return Err(Error(format!(
            "database schema version {have} is newer than this tool ({}); update spirelens-db",
            latest_schema_version()
        )));
    }
    let mut vacuum = false;
    for m in MIGRATIONS {
        if m.version <= have {
            continue;
        }
        vacuum = vacuum || (m.vacuum && have > 0);
        let tx = db.unchecked_transaction()?;
        tx.execute_batch(m.sql).map_err(|e| {
            Error(format!(
                "migration {} ({}): {}",
                m.version,
                m.description,
                sql_error_text(&e)
            ))
        })?;
        tx.execute(
            "INSERT INTO schema_version (version, description, applied_at) VALUES (?, ?, ?)",
            rusqlite::params![m.version, m.description, crate::gotime::now_utc()],
        )?;
        tx.commit()?;
    }
    if vacuum {
        db.execute_batch("VACUUM")
            .map_err(|e| Error(format!("vacuum after migration: {}", sql_error_text(&e))))?;
    }
    Ok(())
}

// ------------------------------------------------------------------ SQL values

/// A value bound to a statement as Go bound it: nil, int64, float64 or a string's bytes
/// (TEXT, whatever bytes the string held).
#[derive(Clone, Debug, PartialEq)]
pub enum Sv {
    Null,
    Int(i64),
    Real(f64),
    Text(Vec<u8>),
}

impl ToSql for Sv {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(match self {
            Sv::Null => ToSqlOutput::Borrowed(ValueRef::Null),
            Sv::Int(n) => ToSqlOutput::Borrowed(ValueRef::Integer(*n)),
            Sv::Real(f) => ToSqlOutput::Borrowed(ValueRef::Real(*f)),
            Sv::Text(b) => ToSqlOutput::Borrowed(ValueRef::Text(b)),
        })
    }
}

impl From<&str> for Sv {
    fn from(s: &str) -> Sv {
        Sv::Text(s.as_bytes().to_vec())
    }
}

impl From<String> for Sv {
    fn from(s: String) -> Sv {
        Sv::Text(s.into_bytes())
    }
}

impl From<i64> for Sv {
    fn from(n: i64) -> Sv {
        Sv::Int(n)
    }
}

impl From<usize> for Sv {
    fn from(n: usize) -> Sv {
        Sv::Int(n as i64)
    }
}

impl From<bool> for Sv {
    fn from(b: bool) -> Sv {
        Sv::Int(b as i64)
    }
}

impl From<Option<i64>> for Sv {
    fn from(n: Option<i64>) -> Sv {
        n.map_or(Sv::Null, Sv::Int)
    }
}

impl From<Option<bool>> for Sv {
    fn from(b: Option<bool>) -> Sv {
        b.map_or(Sv::Null, |b| Sv::Int(b as i64))
    }
}

impl From<Option<String>> for Sv {
    fn from(s: Option<String>) -> Sv {
        s.map_or(Sv::Null, Sv::from)
    }
}

impl From<&Option<String>> for Sv {
    fn from(s: &Option<String>) -> Sv {
        s.as_ref().map_or(Sv::Null, |s| Sv::from(s.as_str()))
    }
}

/// Go's nullString: "" is NULL.
pub fn null_string(s: &str) -> Sv {
    if s.is_empty() { Sv::Null } else { Sv::from(s) }
}

/// Go's rawJSON: the raw JSON text, or NULL for an absent or literal-null value.
pub fn raw_json(raw: &[u8]) -> Sv {
    let t = trim_space(raw);
    if t.is_empty() || t == b"null" {
        Sv::Null
    } else {
        Sv::Text(t.to_vec())
    }
}

/// bytes.TrimSpace: ASCII white space and Unicode spaces at both ends.
pub fn trim_space(b: &[u8]) -> &[u8] {
    let is_ascii_space = |c: u8| matches!(c, b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r' | b' ');
    let mut s = 0;
    let mut e = b.len();
    while s < e {
        if is_ascii_space(b[s]) {
            s += 1;
            continue;
        }
        if b[s] >= 0x80 {
            let (c, n) = crate::gojson::decode_rune(&b[s..]);
            if c.is_whitespace() && !(c == '\u{fffd}' && n == 1) {
                s += n;
                continue;
            }
        }
        break;
    }
    while e > s {
        if is_ascii_space(b[e - 1]) {
            e -= 1;
            continue;
        }
        if b[e - 1] >= 0x80 {
            // the last rune
            let mut st = e - 1;
            while st > s && b[st] & 0xc0 == 0x80 && e - st < 4 {
                st -= 1;
            }
            let (c, n) = crate::gojson::decode_rune(&b[st..e]);
            if st + n == e && c.is_whitespace() && c != '\u{fffd}' {
                e = st;
                continue;
            }
        }
        break;
    }
    &b[s..e]
}

/// Go's numberValue: a JSON number as INTEGER when it fits int64, as REAL when it has a
/// fraction or exponent, else TEXT (a ulong past int64).
pub fn number_value(n: &str) -> Sv {
    if n.is_empty() {
        return Sv::Null;
    }
    if let Some(v) = crate::gojson::go_parse_int(n) {
        return Sv::Int(v);
    }
    if let Some(f) = go_parse_float(n)
        && n.contains(['.', 'e', 'E'])
    {
        return Sv::Real(f);
    }
    Sv::from(n)
}

/// strconv.ParseFloat(s, 64) for a JSON number's text: Ok unless it is out of range.
pub fn go_parse_float(s: &str) -> Option<f64> {
    let f: f64 = s.parse().ok()?;
    if f.is_infinite() { None } else { Some(f) }
}

/// A column read back the way Go scanned it.
#[derive(Clone, Debug, PartialEq)]
pub enum Col {
    Null,
    Int(i64),
    Real(f64),
    Text(Vec<u8>),
    Blob(Vec<u8>),
}

impl Col {
    pub fn read(r: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<Col> {
        Ok(match r.get_ref(i)? {
            ValueRef::Null => Col::Null,
            ValueRef::Integer(n) => Col::Int(n),
            ValueRef::Real(f) => Col::Real(f),
            ValueRef::Text(b) => Col::Text(b.to_vec()),
            ValueRef::Blob(b) => Col::Blob(b.to_vec()),
        })
    }

    /// sql.NullString: NULL is None; a number becomes its decimal text, as database/sql
    /// converts it.
    pub fn ns(&self) -> Option<String> {
        match self {
            Col::Null => None,
            Col::Int(n) => Some(n.to_string()),
            Col::Real(f) => Some(crate::gojson::go_fmt_float(*f)),
            Col::Text(b) | Col::Blob(b) => Some(crate::gojson::lossy(b)),
        }
    }

    /// sql.NullString's bytes, for text that may not be UTF-8 (a raw JSON column).
    pub fn nbytes(&self) -> Option<Vec<u8>> {
        match self {
            Col::Text(b) | Col::Blob(b) => Some(b.clone()),
            Col::Null => None,
            other => other.ns().map(String::into_bytes),
        }
    }

    /// sql.NullInt64, with database/sql's conversion error for a value that isn't one.
    pub fn ni(&self) -> std::result::Result<Option<i64>, String> {
        match self {
            Col::Null => Ok(None),
            Col::Int(n) => Ok(Some(*n)),
            Col::Real(f) => {
                let s = crate::gojson::go_fmt_float(*f);
                s.parse::<i64>().map(Some).map_err(|_| {
                    format!(
                        "converting driver.Value type float64 ({}) to a int64: invalid syntax",
                        crate::gojson::go_quote(&s)
                    )
                })
            }
            Col::Text(b) | Col::Blob(b) => {
                let s = crate::gojson::lossy(b);
                crate::gojson::go_parse_int(s.trim_start_matches('+'))
                    .map(Some)
                    .ok_or_else(|| {
                        format!(
                            "converting driver.Value type string ({}) to a int64: invalid syntax",
                            crate::gojson::go_quote(&s)
                        )
                    })
            }
        }
    }

    /// sql.NullBool: 1 and 0 (and Go's other bool spellings in text).
    pub fn nb(&self) -> std::result::Result<Option<bool>, String> {
        match self {
            Col::Null => Ok(None),
            Col::Int(1) => Ok(Some(true)),
            Col::Int(0) => Ok(Some(false)),
            Col::Int(n) => Err(format!("sql/driver: couldn't convert {n} into type bool")),
            Col::Text(b) | Col::Blob(b) => match crate::gojson::lossy(b).as_str() {
                "1" | "t" | "T" | "TRUE" | "true" | "True" => Ok(Some(true)),
                "0" | "f" | "F" | "FALSE" | "false" | "False" => Ok(Some(false)),
                s => Err(format!(
                    "sql/driver: couldn't convert {} into type bool",
                    crate::gojson::go_quote(s)
                )),
            },
            Col::Real(f) => Err(format!(
                "sql/driver: couldn't convert {} (float64) into type bool",
                crate::gojson::go_fmt_float(*f)
            )),
        }
    }
}

/// A row's columns, read as Go's Scan would.
pub fn cols(r: &rusqlite::Row<'_>, n: usize) -> rusqlite::Result<Vec<Col>> {
    (0..n).map(|i| Col::read(r, i)).collect()
}

/// Runs a query and collects every row's columns.
pub fn query_all(db: &Connection, sql: &str, params: &[&dyn ToSql]) -> Result<Vec<Vec<Col>>> {
    let mut stmt = db.prepare(sql)?;
    let n = stmt.column_count();
    let rows = stmt.query_map(params, |r| cols(r, n))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// One row, or None for no rows (sql.ErrNoRows).
pub fn query_one(db: &Connection, sql: &str, params: &[&dyn ToSql]) -> Result<Option<Vec<Col>>> {
    let mut stmt = db.prepare(sql)?;
    let n = stmt.column_count();
    Ok(stmt.query_row(params, |r| cols(r, n)).optional()?)
}

/// Raises a database/sql Scan conversion error as Go's "sql: Scan error on column index N".
pub fn scan_err(index: usize, name: &str, e: String) -> Error {
    Error(format!(
        "sql: Scan error on column index {index}, name {}: {e}",
        crate::gojson::go_quote(name)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // A migrated database has the taken-over tag columns on both tables a taken-over run
    // lands in (docs/replay-player.md, "Taking over").
    #[test]
    fn open_has_taken_over_columns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs.db");
        let db = open(path.to_str().unwrap()).unwrap();
        for table in ["recordings", "spirelens_runs"] {
            for column in ["taken_over_from_game_start_time", "taken_over_at_floor"] {
                let n: i64 = db
                    .query_row(
                        "SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = ?",
                        [table, column],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(n, 1, "{table}.{column} missing");
            }
        }
        assert_eq!(current_version(&db).unwrap(), latest_schema_version());
    }

    #[test]
    fn numbers_store_as_go_stored_them() {
        assert_eq!(number_value(""), Sv::Null);
        assert_eq!(number_value("12"), Sv::Int(12));
        assert_eq!(number_value("1.5"), Sv::Real(1.5));
        assert_eq!(number_value("1e3"), Sv::Real(1000.0));
        assert_eq!(
            number_value("18446744073709551615"),
            Sv::from("18446744073709551615")
        );
        assert_eq!(raw_json(b"  null "), Sv::Null);
        assert_eq!(raw_json(b" [1] "), Sv::from("[1]"));
    }
}
