//! The headline queries `spirelens-db stats` prints. They double as worked examples of the
//! schema (docs/run-database.md).

use rusqlite::Connection;

use super::{Col, Error, Result};
use crate::tabwriter::TabWriter;

const STATS_QUERIES: &[(&str, &str)] = &[
    ("Runs by source", "
		SELECT sources, count(*) AS runs FROM runs GROUP BY sources ORDER BY runs DESC"),
    ("Overall (finished runs; win rate = wins / finished)", "
		SELECT count(*) AS runs,
		       sum(outcome = 'win') AS wins,
		       sum(outcome = 'loss') AS losses,
		       sum(outcome = 'abandoned') AS abandoned,
		       sum(outcome = 'in_progress' OR outcome IS NULL) AS unfinished,
		       printf('%.1f%%', 100.0 * sum(outcome = 'win') / nullif(sum(outcome IN ('win','loss','abandoned')), 0)) AS win_rate
		FROM runs"),
    ("By character", "
		SELECT coalesce(character, '?') AS character, count(*) AS runs,
		       sum(outcome = 'win') AS wins, sum(outcome = 'loss') AS losses, sum(outcome = 'abandoned') AS abandoned,
		       printf('%.1f%%', 100.0 * sum(outcome = 'win') / nullif(sum(outcome IN ('win','loss','abandoned')), 0)) AS win_rate,
		       printf('%.1f', avg(floor_reached)) AS avg_floor
		FROM runs GROUP BY character ORDER BY runs DESC"),
    ("By ascension", "
		SELECT coalesce(ascension, -1) AS ascension, count(*) AS runs, sum(outcome = 'win') AS wins,
		       printf('%.1f%%', 100.0 * sum(outcome = 'win') / nullif(sum(outcome IN ('win','loss','abandoned')), 0)) AS win_rate
		FROM runs GROUP BY ascension ORDER BY ascension"),
    ("Most-picked cards (card rewards, game history)", "
		SELECT item_id AS card, sum(was_picked) AS picked, count(*) AS offered,
		       printf('%.0f%%', 100.0 * sum(was_picked) / count(*)) AS pick_rate
		FROM run_choices WHERE kind = 'card'
		GROUP BY item_id ORDER BY picked DESC, offered DESC LIMIT 15"),
    ("Cards in winning final decks (min 5 decks)", "
		SELECT d.card_id AS card, count(DISTINCT d.game_start_time) AS winning_decks
		FROM run_deck d JOIN runs r USING (game_start_time)
		WHERE r.outcome = 'win'
		GROUP BY d.card_id HAVING winning_decks >= 5
		ORDER BY winning_decks DESC LIMIT 10"),
    ("Deadliest encounters", "
		SELECT killed_by, count(*) AS deaths FROM runs
		WHERE outcome = 'loss' AND killed_by IS NOT NULL
		GROUP BY killed_by ORDER BY deaths DESC LIMIT 10"),
    ("Most-played cards (SpireLens stats)", "
		SELECT card_id AS card, sum(plays) AS plays, sum(total_effective) AS effective_damage,
		       count(DISTINCT run_id) AS runs
		FROM spirelens_card_aggregates
		GROUP BY card_id ORDER BY plays DESC LIMIT 10"),
    ("Recorded decisions (training records)", "
		SELECT coalesce(kind, '?') AS kind, count(*) AS records, sum(canonical) AS canonical,
		       sum(options_complete = 0) AS partial_options, sum(chosen_index IS NULL) AS no_chosen_index
		FROM decisions GROUP BY kind ORDER BY records DESC"),
    ("Recordings", "
		SELECT r.game_start_time, coalesce(r.character, '?') AS character, coalesce(ru.outcome, '?') AS outcome,
		       r.max_canonical_floor AS floor, r.event_count AS events, r.branch_count AS branches,
		       r.decision_count AS decisions, r.canonical_decision_count AS canonical, r.torn_line_count AS torn
		FROM recordings r LEFT JOIN runs ru USING (game_start_time) ORDER BY r.game_start_time"),
];

/// Runs the headline queries and writes them as aligned tables, flushing each to `w` as Go
/// did, so what printed before an error stays printed.
pub fn print_stats(db: &Connection, w: &mut dyn std::io::Write) -> Result<()> {
    for (title, sql) in STATS_QUERIES {
        let _ = write!(w, "\n== {title}\n");
        print_query(db, w, sql).map_err(|e| Error(format!("{title}: {e}")))?;
    }
    Ok(())
}

/// The row count of every table, in schema order.
pub fn table_counts(db: &Connection) -> Result<Vec<(String, String)>> {
    let mut names = Vec::new();
    for r in super::query_all(
        db,
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY rowid",
        &[],
    )? {
        names.push(r[0].ns().unwrap_or_default());
    }
    let mut out = Vec::new();
    for n in names {
        let c: i64 = db.query_row(&format!("SELECT count(*) FROM \"{n}\""), [], |r| r.get(0))?;
        out.push((n, c.to_string()));
    }
    Ok(out)
}

fn print_query(db: &Connection, w: &mut dyn std::io::Write, query: &str) -> Result<()> {
    let mut stmt = db.prepare(query)?;
    let cols: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    let mut tw = TabWriter::new(0, 0, 2, b' ', 0);
    tw.write_str(&format!("{}\n", cols.join("\t")));
    let mut rows = stmt.query([])?;
    let mut n = 0;
    let mut result = Ok(());
    loop {
        match rows.next() {
            Ok(Some(row)) => {
                let mut cells: Vec<Vec<u8>> = Vec::with_capacity(cols.len());
                for i in 0..cols.len() {
                    cells.push(match Col::read(row, i)? {
                        Col::Null => b"-".to_vec(),
                        Col::Int(v) => v.to_string().into_bytes(),
                        Col::Real(f) => crate::gojson::go_fmt_float(f).into_bytes(),
                        Col::Text(b) | Col::Blob(b) => b,
                    });
                }
                let mut line = cells.join(&b'\t');
                line.push(b'\n');
                tw.write(&line);
                n += 1;
            }
            Ok(None) => break,
            Err(e) => {
                result = Err(Error::from(e));
                break;
            }
        }
    }
    if result.is_ok() && n == 0 {
        tw.write_str("(no rows)\n");
    }
    if result.is_ok() {
        tw.flush();
    }
    let _ = w.write_all(&tw.take());
    result
}
