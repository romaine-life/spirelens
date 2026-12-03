//! export-decisions: canonical decision records as JSONL training data, each with its run's
//! outcome, character and ascension labels.

use std::io::Write;

use rusqlite::Connection;
use rusqlite::types::ToSql;

use super::{Col, Error, Result};
use crate::gojson::W;

/// Which decision records export-decisions writes.
#[derive(Default)]
pub struct ExportOptions {
    /// Omit the record's hidden block (true draw order, monster moves): information the
    /// player could not see.
    pub drop_hidden: bool,
    /// Also write records from abandoned branches (save-scums, restarts, undone deaths),
    /// marked canonical=false.
    pub include_abandoned: bool,
    /// Skip runs whose outcome is not win/loss/abandoned.
    pub finished_only: bool,
    /// When non-empty, keep only these decision kinds.
    pub kinds: Vec<String>,
}

/// rawOrNull: the column's JSON text, or null for NULL or "".
fn raw_or_null(w: &mut W, c: &Col) {
    match c.nbytes() {
        Some(b) if !b.is_empty() => w.raw(&b),
        _ => w.null(),
    }
}

/// numberRaw: a column holding a JSON number (INTEGER, REAL or TEXT for an oversized ulong)
/// written back as a JSON number.
fn number_raw(w: &mut W, c: &Col) {
    match c {
        Col::Null => w.null(),
        Col::Int(n) => w.i64(*n),
        Col::Real(f) => w.f64(*f),
        Col::Text(b) | Col::Blob(b) => w.raw(b),
    }
}

/// Streams decision records as JSONL to `out`, in run then dseq order. Returns the number
/// written.
pub fn export_decisions(db: &Connection, out: &mut dyn Write, opts: &ExportOptions) -> Result<i64> {
    let mut wheres: Vec<String> = Vec::new();
    let mut args: Vec<String> = Vec::new();
    if !opts.include_abandoned {
        wheres.push("d.canonical = 1".into());
    }
    if opts.finished_only {
        wheres.push("r.outcome IN ('win', 'loss', 'abandoned')".into());
    }
    if !opts.kinds.is_empty() {
        wheres.push(format!(
            "d.kind IN (?{})",
            ", ?".repeat(opts.kinds.len() - 1)
        ));
        args.extend(opts.kinds.iter().cloned());
    }
    let mut query = String::from(
        "
		SELECT d.game_start_time, d.dseq, d.event_seq, d.canonical, d.format_version, d.t, d.kind, d.phase, d.player,
		       d.floor, d.act, d.coord, d.in_combat, d.run_time,
		       d.state_json, d.options_json, d.options_complete, d.selection_json, d.chosen_json, d.chosen_index,
		       d.chosen_indexes_json, d.hidden_json, d.notes_json,
		       r.outcome, r.character, r.ascension, r.floor_reached, r.killed_by, r.game_version, r.game_commit
		FROM decisions d LEFT JOIN runs r USING (game_start_time)",
    );
    if !wheres.is_empty() {
        query.push_str(" WHERE ");
        query.push_str(&wheres.join(" AND "));
    }
    query.push_str(" ORDER BY d.game_start_time, d.dseq");

    let mut stmt = db.prepare(&query)?;
    let names: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    let params: Vec<&dyn ToSql> = args.iter().map(|a| a as &dyn ToSql).collect();
    let mut rows = stmt.query(params.as_slice())?;
    let mut buf = std::io::BufWriter::with_capacity(1 << 20, out);
    let mut n = 0i64;
    while let Some(row) = rows.next()? {
        let c = super::cols(row, names.len())?;
        let int = |i: usize| c[i].ni().map_err(|e| super::scan_err(i, &names[i], e));
        let required = |i: usize| -> Result<i64> {
            int(i)?.ok_or_else(|| {
                super::scan_err(
                    i,
                    &names[i],
                    "converting NULL to int64 is unsupported".into(),
                )
            })
        };
        let game_start_time = required(0)?;
        let dseq = required(1)?;
        let event_seq = int(2)?;
        let canonical = int(3)?.is_some_and(|v| v != 0);
        let format_version = int(4)?;
        let (floor, act, in_combat) = (int(9)?, int(10)?, int(12)?);
        let options_complete = int(16)?;
        let chosen_index = int(19)?;
        let (ascension, floor_reached) = (int(25)?, int(26)?);

        let mut w = W::new(false);
        let mut first = true;
        w.b.push(b'{');
        w.key(&mut first, "game_start_time");
        w.i64(game_start_time);
        w.key(&mut first, "dseq");
        w.i64(dseq);
        w.key(&mut first, "event_seq");
        w.opt_i64(&event_seq);
        w.key(&mut first, "canonical");
        w.boolean(canonical);
        w.key(&mut first, "format_version");
        w.opt_i64(&format_version);
        w.key(&mut first, "t");
        w.opt_str(&c[5].ns());
        w.key(&mut first, "kind");
        w.opt_str(&c[6].ns());
        w.key(&mut first, "phase");
        w.opt_str(&c[7].ns());
        w.key(&mut first, "player");
        number_raw(&mut w, &c[8]);
        w.key(&mut first, "context");
        {
            let mut f2 = true;
            w.b.push(b'{');
            w.key(&mut f2, "floor");
            w.opt_i64(&floor);
            w.key(&mut f2, "act");
            w.opt_i64(&act);
            w.key(&mut f2, "coord");
            w.opt_str(&c[11].ns());
            w.key(&mut f2, "in_combat");
            w.opt_bool(&in_combat.map(|v| v != 0));
            w.key(&mut f2, "run_time");
            number_raw(&mut w, &c[13]);
            w.b.push(b'}');
        }
        w.key(&mut first, "state");
        raw_or_null(&mut w, &c[14]);
        w.key(&mut first, "options");
        raw_or_null(&mut w, &c[15]);
        w.key(&mut first, "options_complete");
        w.opt_bool(&options_complete.map(|v| v != 0));
        w.key(&mut first, "selection");
        raw_or_null(&mut w, &c[17]);
        w.key(&mut first, "chosen");
        raw_or_null(&mut w, &c[18]);
        w.key(&mut first, "chosen_index");
        w.opt_i64(&chosen_index);
        w.key(&mut first, "chosen_indexes");
        raw_or_null(&mut w, &c[20]);
        if !opts.drop_hidden {
            w.key(&mut first, "hidden");
            raw_or_null(&mut w, &c[21]);
        }
        w.key(&mut first, "notes");
        raw_or_null(&mut w, &c[22]);
        w.key(&mut first, "labels");
        {
            let outcome = c[23].ns();
            let mut f2 = true;
            w.b.push(b'{');
            w.key(&mut f2, "outcome");
            w.opt_str(&outcome);
            w.key(&mut f2, "win");
            let win = outcome
                .as_ref()
                .filter(|o| o.as_str() != "in_progress")
                .map(|o| o == "win");
            w.opt_bool(&win);
            w.key(&mut f2, "character");
            w.opt_str(&c[24].ns());
            w.key(&mut f2, "ascension");
            w.opt_i64(&ascension);
            w.key(&mut f2, "floor_reached");
            w.opt_i64(&floor_reached);
            w.key(&mut f2, "killed_by");
            w.opt_str(&c[27].ns());
            w.key(&mut f2, "game_version");
            w.opt_str(&c[28].ns());
            w.key(&mut f2, "game_commit");
            w.opt_str(&c[29].ns());
            w.b.push(b'}');
        }
        w.b.extend_from_slice(b"}\n");
        buf.write_all(&w.b).map_err(|e| Error(super::os_text(&e)))?;
        n += 1;
    }
    buf.flush().map_err(|e| Error(super::os_text(&e)))?;
    Ok(n)
}
