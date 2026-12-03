//! SpireLens's per-run stat records: runs/<run_id>.json (Core/RunData.cs, snake_case JSON).
//! Only run-level linkage and a handful of headline aggregate numbers are typed; everything
//! else stays reachable through raw_json.

use std::collections::BTreeMap;

use rusqlite::Connection;

use super::ingest::{
    Ingester, SourceReport, exec, load_sources, put_source, read_file_stable, sha256_hex, stat,
};
use super::{Error, Result, Sv, null_string, number_value};
use crate::gojson::{self, Dec, Val};
use crate::gopath;

/// The taken_over tag of a stats record or recording header (TakenOverInfo in
/// Core/Replay/TakenOverRun.cs).
#[derive(Default)]
pub struct TakenOver {
    pub from_game_start_time: Option<i64>,
    pub from_floor: Option<i64>,
}

pub fn dec_taken_over(d: &mut Dec, v: &Val, t: &mut Option<TakenOver>) {
    if !Dec::allocates(v) {
        *t = None;
        return;
    }
    let t = t.get_or_insert_with(TakenOver::default);
    d.object(
        v,
        "takenOver",
        "rundb.takenOver",
        &["from_game_start_time", "from_floor"],
        |d, f, v| match f {
            "from_game_start_time" => d.opt_i64(v, &mut t.from_game_start_time),
            _ => d.opt_i64(v, &mut t.from_floor),
        },
    );
}

#[derive(Default)]
struct SpireLensRun {
    run_id: String,
    started_at: String,
    updated_at: String,
    ended_at: Option<String>,
    character: Option<String>,
    ascension: Option<i64>,
    floor_reached: Option<i64>,
    outcome: String,
    game_start_time: Option<i64>,
    taken_over: Option<TakenOver>,
    aggregates: Option<BTreeMap<String, Vec<u8>>>,
    relic_aggregates: Option<BTreeMap<String, Vec<u8>>>,
    events: Option<Vec<()>>,
}

fn dec_run(d: &mut Dec, v: &Val, r: &mut SpireLensRun) {
    const FIELDS: &[&str] = &[
        "run_id",
        "started_at",
        "updated_at",
        "ended_at",
        "character",
        "ascension",
        "floor_reached",
        "outcome",
        "game_start_time",
        "taken_over",
        "aggregates",
        "relic_aggregates",
        "events",
    ];
    d.object(
        v,
        "spirelensRun",
        "rundb.spirelensRun",
        FIELDS,
        |d, f, v| match f {
            "run_id" => d.string(v, &mut r.run_id),
            "started_at" => d.string(v, &mut r.started_at),
            "updated_at" => d.string(v, &mut r.updated_at),
            "ended_at" => d.opt_string(v, &mut r.ended_at),
            "character" => d.opt_string(v, &mut r.character),
            "ascension" => d.opt_i64(v, &mut r.ascension),
            "floor_reached" => d.opt_i64(v, &mut r.floor_reached),
            "outcome" => d.string(v, &mut r.outcome),
            "game_start_time" => d.opt_i64(v, &mut r.game_start_time),
            "taken_over" => dec_taken_over(d, v, &mut r.taken_over),
            "aggregates" => d.raw_map(v, &mut r.aggregates),
            "relic_aggregates" => d.raw_map(v, &mut r.relic_aggregates),
            _ => d.slice(v, &mut r.events, "[]json.RawMessage", |_, _, _: &mut ()| {}),
        },
    );
}

const CARD_FIELDS: &[&str] = &[
    "plays",
    "combats_in_deck",
    "turns_in_deck",
    "times_drawn",
    "total_intended",
    "total_effective",
    "total_blocked",
    "total_overkill",
    "kills",
    "total_energy_spent",
    "total_block_gained",
    "total_block_effective",
    "times_exhausted",
    "floor_added",
    "initial_upgrade_level",
];

const RELIC_FIELDS: &[&str] = &[
    "activations",
    "energy_generated",
    "additional_cards_drawn",
    "additional_block_gained",
    "total_healing_restored",
];

/// An aggregate's json.Number fields (by name) and its removed flag, or Go's decode error.
fn dec_aggregate(
    raw: &[u8],
    name: &'static str,
    ty: &str,
    numbers: &'static [&'static str],
    with_removed: bool,
) -> std::result::Result<(BTreeMap<&'static str, String>, Option<bool>), String> {
    let v = gojson::parse(raw)?;
    let mut d = Dec::new(raw);
    let mut out: BTreeMap<&'static str, String> = BTreeMap::new();
    let mut removed = None;
    let mut fields: Vec<&'static str> = numbers.to_vec();
    if with_removed {
        fields.push("removed");
    }
    d.object(&v, name, ty, &fields, |d, f, v| {
        if f == "removed" {
            d.opt_bool(v, &mut removed);
        } else {
            d.number(v, out.entry(f).or_default());
        }
    });
    d.finish()?;
    Ok((out, removed))
}

/// splitInstanceKey splits "CARD.STRIKE_IRONCLAD#3" into ("CARD.STRIKE_IRONCLAD", 3). A
/// pooled key without "#n" returns (key, NULL).
fn split_instance_key(key: &str) -> (&str, Sv) {
    let Some(i) = key.rfind('#') else {
        return (key, Sv::Null);
    };
    match gojson::go_parse_int(&key[i + 1..]) {
        Some(n) => (&key[..i], Sv::Int(n)),
        None => (key, Sv::Null),
    }
}

pub fn ingest_spirelens_runs(ing: &mut Ingester, dir: &str, rep: &mut SourceReport) -> Result<()> {
    let prior = load_sources(ing.db, "spirelens")?;
    let entries = match super::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            ing.warnf(format!(
                "spirelens: cannot list {dir}: {}",
                super::read_dir_err(dir, &e)
            ));
            return Ok(());
        }
    };
    let mut names = Vec::new();
    for ent in entries {
        if ent.is_dir {
            continue;
        }
        // Only <run_id>.json; *.json.*.bak repair backups are not run records.
        if !gopath::ext(&ent.name).eq_ignore_ascii_case(".json") {
            rep.note("ignored_non_json_files", 1);
            continue;
        }
        names.push(ent.name);
    }
    names.sort();

    for name in names {
        rep.seen += 1;
        let path = gopath::join2(dir, &name);
        let meta = match stat(&path) {
            Ok(m) => m,
            Err(e) => {
                ing.warnf(format!("spirelens: cannot stat {path}: {e}"));
                rep.failed += 1;
                continue;
            }
        };
        let (size0, mtime0) = super::ingest::size_mtime(&meta);
        if let Some(p) = prior.get(&path)
            && !ing.opts.force
            && p.unchanged(size0, mtime0)
        {
            rep.unchanged += 1;
            continue;
        }
        let (content, size, mtime) = match read_file_stable(&path) {
            Ok(r) => r,
            Err(e) => {
                ing.warnf(format!("spirelens: cannot read {path}: {e}"));
                rep.failed += 1;
                continue;
            }
        };
        let sha = sha256_hex(&content);
        if let Some(p) = prior.get(&path)
            && !ing.opts.force
            && p.fingerprint == sha
            && p.status == "ok"
        {
            // Touched but identical: just remember the new mtime.
            put_source(
                ing.db,
                &ing.now,
                &path,
                "spirelens",
                size,
                mtime,
                &sha,
                p.start_time,
                "ok",
                "",
            )?;
            rep.unchanged += 1;
            continue;
        }

        let mut run = SpireLensRun::default();
        let decoded = gojson::parse(&content).and_then(|v| {
            let mut d = Dec::new(&content);
            dec_run(&mut d, &v, &mut run);
            d.finish()
        });
        if let Err(e) = decoded {
            ing.warnf(format!("spirelens: skipping malformed {path}: {e}"));
            rep.failed += 1;
            put_source(
                ing.db,
                &ing.now,
                &path,
                "spirelens",
                size,
                mtime,
                &sha,
                None,
                "error",
                &e,
            )?;
            continue;
        }
        if run.run_id.is_empty() {
            let ext = gopath::ext(&name);
            run.run_id = name.strip_suffix(ext).unwrap_or(&name).to_string();
            rep.note("run_id_from_file_name", 1);
        }
        if run.game_start_time.is_none() {
            rep.note("records_without_game_start_time", 1);
        }

        let tx = ing.db.unchecked_transaction()?;
        write_spirelens_run(&tx, &path, &run, &content, rep)
            .map_err(|e| Error(format!("{path}: {e}")))?;
        put_source(
            &tx,
            &ing.now,
            &path,
            "spirelens",
            size,
            mtime,
            &sha,
            run.game_start_time,
            "ok",
            "",
        )?;
        tx.commit()?;
        rep.ingested += 1;
    }
    Ok(())
}

fn write_spirelens_run(
    tx: &Connection,
    path: &str,
    run: &SpireLensRun,
    content: &[u8],
    rep: &mut SourceReport,
) -> Result<()> {
    for table in [
        "spirelens_card_aggregates",
        "spirelens_relic_aggregates",
        "spirelens_runs",
    ] {
        exec(
            tx,
            &format!("DELETE FROM {table} WHERE run_id = ?"),
            &[Sv::from(run.run_id.as_str())],
        )?;
    }
    let (taken_from, taken_floor) = match &run.taken_over {
        Some(t) => (Sv::from(t.from_game_start_time), Sv::from(t.from_floor)),
        None => (Sv::Null, Sv::Null),
    };
    exec(
        tx,
        "
		INSERT INTO spirelens_runs (run_id, game_start_time, source_path, started_at, updated_at, ended_at, character,
			ascension, floor_reached, outcome, card_instance_count, relic_count, event_count, raw_json,
			taken_over_from_game_start_time, taken_over_at_floor)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Sv::from(run.run_id.as_str()),
            Sv::from(run.game_start_time),
            Sv::from(path),
            null_string(&run.started_at),
            null_string(&run.updated_at),
            Sv::from(&run.ended_at),
            Sv::from(&run.character),
            Sv::from(run.ascension),
            Sv::from(run.floor_reached),
            null_string(&run.outcome),
            Sv::from(run.aggregates.as_ref().map_or(0, BTreeMap::len)),
            Sv::from(run.relic_aggregates.as_ref().map_or(0, BTreeMap::len)),
            Sv::from(run.events.as_ref().map_or(0, Vec::len)),
            Sv::Text(content.to_vec()),
            taken_from,
            taken_floor,
        ],
    )?;

    for (key, raw) in run.aggregates.iter().flatten() {
        let Ok((n, removed)) = dec_aggregate(
            raw,
            "spirelensCardAggregate",
            "rundb.spirelensCardAggregate",
            CARD_FIELDS,
            true,
        ) else {
            rep.note("malformed_card_aggregates", 1);
            continue;
        };
        let num = |f: &str| number_value(n.get(f).map(String::as_str).unwrap_or(""));
        let (card_id, number) = split_instance_key(key);
        let mut params = vec![
            Sv::from(run.run_id.as_str()),
            Sv::from(key.as_str()),
            Sv::from(card_id),
            number,
        ];
        params.extend(CARD_FIELDS.iter().map(|f| num(f)));
        params.push(Sv::from(removed));
        exec(
            tx,
            "
			INSERT INTO spirelens_card_aggregates (run_id, instance_key, card_id, instance_number, plays, combats_in_deck,
				turns_in_deck, times_drawn, total_intended, total_effective, total_blocked, total_overkill, kills,
				total_energy_spent, total_block_gained, total_block_effective, times_exhausted, floor_added,
				initial_upgrade_level, removed)
			VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &params,
        )?;
    }

    for (key, raw) in run.relic_aggregates.iter().flatten() {
        let Ok((n, _)) = dec_aggregate(
            raw,
            "spirelensRelicAggregate",
            "rundb.spirelensRelicAggregate",
            RELIC_FIELDS,
            false,
        ) else {
            rep.note("malformed_relic_aggregates", 1);
            continue;
        };
        let num = |f: &str| number_value(n.get(f).map(String::as_str).unwrap_or(""));
        let mut params = vec![Sv::from(run.run_id.as_str()), Sv::from(key.as_str())];
        params.extend(RELIC_FIELDS.iter().map(|f| num(f)));
        exec(
            tx,
            "
			INSERT INTO spirelens_relic_aggregates (run_id, relic_id, activations, energy_generated, additional_cards_drawn,
				additional_block_gained, total_healing_restored)
			VALUES (?, ?, ?, ?, ?, ?, ?)",
            &params,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_keys_split() {
        assert_eq!(
            split_instance_key("CARD.STRIKE_IRONCLAD#3"),
            ("CARD.STRIKE_IRONCLAD", Sv::Int(3))
        );
        assert_eq!(split_instance_key("CARD.X"), ("CARD.X", Sv::Null));
        assert_eq!(split_instance_key("CARD.X#y"), ("CARD.X#y", Sv::Null));
    }

    #[test]
    fn a_mistyped_aggregate_is_malformed() {
        assert!(
            dec_aggregate(
                br#"{"plays":"x"}"#,
                "spirelensCardAggregate",
                "rundb.spirelensCardAggregate",
                CARD_FIELDS,
                true
            )
            .is_err()
        );
        assert!(
            dec_aggregate(
                br#"{"removed":3}"#,
                "spirelensCardAggregate",
                "rundb.spirelensCardAggregate",
                CARD_FIELDS,
                true
            )
            .is_err()
        );
        let (n, removed) = dec_aggregate(
            br#"{"plays":2,"Kills":"7","removed":true}"#,
            "spirelensCardAggregate",
            "rundb.spirelensCardAggregate",
            CARD_FIELDS,
            true,
        )
        .unwrap();
        assert_eq!(n.get("plays").map(String::as_str), Some("2"));
        assert_eq!(n.get("kills").map(String::as_str), Some("7"));
        assert_eq!(removed, Some(true));
    }
}
