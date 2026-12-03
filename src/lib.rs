//! spirelens-db builds and queries the SpireLens run database: a SQLite file derived from
//! SpireLens run recordings, the game's own run history files and SpireLens's per-run stat
//! records. It runs outside the game (SQLite never loads into the hot-reloaded Core). See
//! docs/run-database.md.
//!
//! The program is this library's [`run`]; `spirelens-db.exe` is a thin main around it, so
//! the world can link the same `run` as a role later (ATT-55).

mod cli;
pub mod goflag;
pub mod gojson;
pub mod gopath;
pub mod gotime;
pub mod replayformat;
pub mod rundb;
pub mod runweb;
pub mod tabwriter;

use std::ffi::OsString;

/// Runs spirelens-db with its arguments (without the program name) and returns the exit
/// code. A panic ends it with exit code 2, as a Go panic did.
pub fn run(args: Vec<OsString>) -> i32 {
    std::panic::catch_unwind(|| cli::run(args)).unwrap_or(2)
}
