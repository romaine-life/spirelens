//! The runs table: one row per game run, derived from the three source tables on every
//! ingest.

use std::collections::BTreeMap;

use rusqlite::Connection;

use super::ingest::{exec, int_col};
use super::{Col, Result, Sv, scan_err};

/// One game run accumulated across the three sources.
#[derive(Default)]
struct RunRow {
    has_recording: bool,
    has_history: bool,
    has_spirelens: bool,

    // history
    h_character: Option<String>,
    h_seed: Option<String>,
    h_game_mode: Option<String>,
    h_build: Option<String>,
    h_killed_enc: Option<String>,
    h_killed_event: Option<String>,
    h_ascension: Option<i64>,
    h_run_time: Option<i64>,
    h_players: Option<i64>,
    h_floors: Option<i64>,
    h_win: Option<bool>,
    h_abandoned: Option<bool>,

    // recording
    r_dir: Option<String>,
    r_character: Option<String>,
    r_seed: Option<String>,
    r_game_mode: Option<String>,
    r_version: Option<String>,
    r_commit: Option<String>,
    r_run_id: Option<String>,
    r_header_outcome: Option<String>,
    r_canonical_outcome: Option<String>,
    r_ended_at: Option<String>,
    r_ascension: Option<i64>,
    r_players: Option<i64>,
    r_final_floor: Option<i64>,
    r_max_floor: Option<i64>,
    r_death_undone: bool,

    // spirelens (the chosen record)
    s_run_id: Option<String>,
    s_character: Option<String>,
    s_outcome: Option<String>,
    s_ended_at: Option<String>,
    s_ascension: Option<i64>,
    s_floor: Option<i64>,
}

fn first_string(vals: &[&Option<String>]) -> Option<String> {
    vals.iter()
        .find_map(|v| v.as_ref().filter(|s| !s.is_empty()).cloned())
}

fn first_int(vals: &[Option<i64>]) -> Option<i64> {
    vals.iter().find_map(|v| *v)
}

impl RunRow {
    /// The run's outcome. The recording's canonical timeline is authoritative when it reached
    /// a run_end, or when it cut one away (a death undo, after which the game's history file
    /// still says "loss" until the run really ends). Otherwise the game's history file, then
    /// the recording header, then the SpireLens record.
    fn outcome(&self) -> Option<String> {
        if self.has_recording {
            if let Some(o) = self.r_canonical_outcome.as_ref().filter(|o| !o.is_empty()) {
                return Some(o.clone());
            }
            if self.r_death_undone {
                return Some("in_progress".to_string());
            }
        }
        if self.has_history {
            return Some(
                if self.h_win == Some(true) {
                    "win"
                } else if self.h_abandoned == Some(true) {
                    "abandoned"
                } else {
                    "loss"
                }
                .to_string(),
            );
        }
        first_string(&[&self.r_header_outcome, &self.s_outcome])
    }
}

struct Scan<'a> {
    row: &'a [Col],
    names: &'static [&'static str],
}

impl Scan<'_> {
    fn s(&self, i: usize) -> Option<String> {
        self.row[i].ns()
    }
    fn i(&self, i: usize) -> Result<Option<i64>> {
        self.row[i].ni().map_err(|e| scan_err(i, self.names[i], e))
    }
    fn b(&self, i: usize) -> Result<Option<bool>> {
        self.row[i].nb().map_err(|e| scan_err(i, self.names[i], e))
    }
    fn st(&self) -> Result<i64> {
        int_col(&self.row[0], 0, self.names[0])
    }
}

/// Rebuilds every runs row from the source tables. It upserts so a column ingest does not
/// own (recorded_build_matches_current) survives. Returns the number of runs.
pub fn refresh_runs(db: &Connection) -> Result<i64> {
    let mut runs: BTreeMap<i64, RunRow> = BTreeMap::new();

    const HIST: &[&str] = &[
        "game_start_time",
        "character",
        "seed",
        "lower(game_mode)",
        "build_id",
        "killed_by_encounter",
        "killed_by_event",
        "ascension",
        "run_time_seconds",
        "player_count",
        "floor_reached",
        "win",
        "was_abandoned",
    ];
    for row in super::query_all(
        db,
        "
		SELECT game_start_time, character, seed, lower(game_mode), build_id, killed_by_encounter, killed_by_event,
		       ascension, run_time_seconds, player_count, floor_reached, win, was_abandoned
		FROM history_runs",
        &[],
    )? {
        let x = Scan { row: &row, names: HIST };
        let r = runs.entry(x.st()?).or_default();
        r.has_history = true;
        r.h_character = x.s(1);
        r.h_seed = x.s(2);
        r.h_game_mode = x.s(3);
        r.h_build = x.s(4);
        r.h_killed_enc = x.s(5);
        r.h_killed_event = x.s(6);
        r.h_ascension = x.i(7)?;
        r.h_run_time = x.i(8)?;
        r.h_players = x.i(9)?;
        r.h_floors = x.i(10)?;
        r.h_win = x.b(11)?;
        r.h_abandoned = x.b(12)?;
    }

    const REC: &[&str] = &[
        "game_start_time",
        "dir",
        "character",
        "seed_string",
        "lower(game_mode)",
        "game_version",
        "game_commit",
        "spirelens_run_id",
        "header_outcome",
        "canonical_outcome",
        "ended_at",
        "ascension",
        "player_count",
        "final_floor",
        "max_canonical_floor",
        "death_undone",
    ];
    for row in super::query_all(
        db,
        "
		SELECT game_start_time, dir, character, seed_string, lower(game_mode), game_version, game_commit, spirelens_run_id,
		       header_outcome, canonical_outcome, ended_at, ascension, player_count, final_floor, max_canonical_floor, death_undone
		FROM recordings",
        &[],
    )? {
        let x = Scan { row: &row, names: REC };
        let st = x.st()?;
        let undone = int_col(&row[15], 15, "death_undone")?;
        let r = runs.entry(st).or_default();
        r.has_recording = true;
        r.r_dir = x.s(1);
        r.r_character = x.s(2);
        r.r_seed = x.s(3);
        r.r_game_mode = x.s(4);
        r.r_version = x.s(5);
        r.r_commit = x.s(6);
        r.r_run_id = x.s(7);
        r.r_header_outcome = x.s(8);
        r.r_canonical_outcome = x.s(9);
        r.r_ended_at = x.s(10);
        r.r_ascension = x.i(11)?;
        r.r_players = x.i(12)?;
        r.r_final_floor = x.i(13)?;
        r.r_max_floor = x.i(14)?;
        r.r_death_undone = undone != 0;
    }

    // SpireLens: several records can share a start time. Prefer the one the recording header
    // names, then the most recently updated.
    struct SlRow {
        run_id: Option<String>,
        character: Option<String>,
        outcome: Option<String>,
        ended_at: Option<String>,
        ascension: Option<i64>,
        floor: Option<i64>,
    }
    const SL: &[&str] = &[
        "game_start_time",
        "run_id",
        "character",
        "outcome",
        "ended_at",
        "updated_at",
        "ascension",
        "floor_reached",
    ];
    let mut by_start: BTreeMap<i64, Vec<SlRow>> = BTreeMap::new();
    for row in super::query_all(
        db,
        "
		SELECT game_start_time, run_id, character, outcome, ended_at, updated_at, ascension, floor_reached
		FROM spirelens_runs WHERE game_start_time IS NOT NULL
		ORDER BY game_start_time, updated_at",
        &[],
    )? {
        let x = Scan {
            row: &row,
            names: SL,
        };
        let st = x.st()?;
        by_start.entry(st).or_default().push(SlRow {
            run_id: x.s(1),
            character: x.s(2),
            outcome: x.s(3),
            ended_at: x.s(4),
            ascension: x.i(6)?,
            floor: x.i(7)?,
        });
    }
    for (st, rows) in by_start {
        let r = runs.entry(st).or_default();
        r.has_spirelens = true;
        let mut chosen = rows.len() - 1; // latest updated_at
        if let Some(want) = &r.r_run_id {
            for (i, x) in rows.iter().enumerate() {
                if x.run_id.as_deref().unwrap_or("") == want {
                    chosen = i;
                }
            }
        }
        let c = &rows[chosen];
        r.s_run_id = c.run_id.clone();
        r.s_character = c.character.clone();
        r.s_outcome = c.outcome.clone();
        r.s_ended_at = c.ended_at.clone();
        r.s_ascension = c.ascension;
        r.s_floor = c.floor;
    }

    let tx = db.unchecked_transaction()?;
    let now = crate::gotime::now_utc();
    for (&st, r) in &runs {
        let mut sources = Vec::new();
        if r.has_recording {
            sources.push("recording");
        }
        if r.has_history {
            sources.push("history");
        }
        if r.has_spirelens {
            sources.push("spirelens");
        }
        let outcome = r.outcome();
        let win = outcome.as_ref().map_or(Sv::Null, |o| Sv::from(o == "win"));
        // A run still in progress (death undone) was not killed by anything yet.
        let killed_by = if outcome.as_deref() != Some("in_progress") {
            first_string(&[&r.h_killed_enc, &r.h_killed_event])
        } else {
            None
        };
        // A canonical recording floor beats a stale history file after a death undo.
        let floor = if r.has_recording && r.r_death_undone && r.r_max_floor.is_some() {
            r.r_max_floor
        } else {
            first_int(&[r.h_floors, r.r_final_floor, r.r_max_floor, r.s_floor])
        };
        exec(
            &tx,
            "
		INSERT INTO runs (game_start_time, started_at, sources, has_recording, has_history, has_spirelens, character,
			ascension, seed, game_mode, game_version, game_commit, player_count, outcome, win, floor_reached, killed_by,
			ended_at, run_time_seconds, recording_dir, spirelens_run_id, refreshed_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
		ON CONFLICT(game_start_time) DO UPDATE SET
			started_at = excluded.started_at, sources = excluded.sources, has_recording = excluded.has_recording,
			has_history = excluded.has_history, has_spirelens = excluded.has_spirelens, character = excluded.character,
			ascension = excluded.ascension, seed = excluded.seed, game_mode = excluded.game_mode,
			game_version = excluded.game_version, game_commit = excluded.game_commit, player_count = excluded.player_count,
			outcome = excluded.outcome, win = excluded.win, floor_reached = excluded.floor_reached,
			killed_by = excluded.killed_by, ended_at = excluded.ended_at, run_time_seconds = excluded.run_time_seconds,
			recording_dir = excluded.recording_dir, spirelens_run_id = excluded.spirelens_run_id,
			refreshed_at = excluded.refreshed_at",
            &[
                Sv::Int(st),
                Sv::from(crate::gotime::unix_to_iso(st)),
                Sv::from(sources.join(",")),
                Sv::from(r.has_recording),
                Sv::from(r.has_history),
                Sv::from(r.has_spirelens),
                Sv::from(first_string(&[&r.h_character, &r.r_character, &r.s_character])),
                Sv::from(first_int(&[r.h_ascension, r.r_ascension, r.s_ascension])),
                Sv::from(first_string(&[&r.h_seed, &r.r_seed])),
                Sv::from(first_string(&[&r.h_game_mode, &r.r_game_mode])),
                Sv::from(first_string(&[&r.h_build, &r.r_version])),
                Sv::from(first_string(&[&r.r_commit])),
                Sv::from(first_int(&[r.h_players, r.r_players])),
                Sv::from(outcome),
                win,
                Sv::from(floor),
                Sv::from(killed_by),
                Sv::from(first_string(&[&r.r_ended_at, &r.s_ended_at])),
                Sv::from(first_int(&[r.h_run_time])),
                Sv::from(first_string(&[&r.r_dir])),
                Sv::from(first_string(&[&r.s_run_id])),
                Sv::from(now.as_str()),
            ],
        )?;
    }
    tx.commit()?;
    Ok(runs.len() as i64)
}
