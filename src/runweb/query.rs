//! The run filter, the results table, the filter vocabularies and playlist run lookups.

use std::collections::{HashMap, HashSet};

use chrono::{Local, NaiveDate, TimeZone};
use rusqlite::Connection;
use rusqlite::types::ToSql;

use super::build::{CurrentBuild, RecordingFacts, Replayability, check_replayable};
use super::playlists::PlaylistRun;
use crate::gojson::{Dec, Val, W};
use crate::gopath;
use crate::rundb::{self, Result, Sv};

/// The run filter the page sends. It is also stored, as sent, in a playlist's informational
/// "filter" field.
#[derive(Default, Debug)]
pub struct Filter {
    pub character: String,
    pub ascension_min: Option<i64>,
    pub ascension_max: Option<i64>,
    /// win | loss | abandoned | in_progress
    pub outcomes: Option<Vec<String>>,
    /// YYYY-MM-DD, local time, inclusive.
    pub date_from: String,
    pub date_to: String,
    pub floor_min: Option<i64>,
    pub floor_max: Option<i64>,
    pub killed_by: String,
    /// Picked at a card reward (game history).
    pub picked_card: String,
    /// In the final relics (game history).
    pub has_relic: String,
    /// any | recorded | history_only
    pub source: String,
    pub playable_only: bool,
}

pub fn dec_filter(d: &mut Dec, v: &Val, f: &mut Filter) {
    const FIELDS: &[&str] = &[
        "character",
        "ascension_min",
        "ascension_max",
        "outcomes",
        "date_from",
        "date_to",
        "floor_min",
        "floor_max",
        "killed_by",
        "picked_card",
        "has_relic",
        "source",
        "playable_only",
    ];
    d.object(v, "Filter", "runweb.Filter", FIELDS, |d, k, v| match k {
        "character" => d.string(v, &mut f.character),
        "ascension_min" => d.opt_i64(v, &mut f.ascension_min),
        "ascension_max" => d.opt_i64(v, &mut f.ascension_max),
        "outcomes" => d.slice(v, &mut f.outcomes, "[]string", |d, v, s: &mut String| {
            d.string(v, s)
        }),
        "date_from" => d.string(v, &mut f.date_from),
        "date_to" => d.string(v, &mut f.date_to),
        "floor_min" => d.opt_i64(v, &mut f.floor_min),
        "floor_max" => d.opt_i64(v, &mut f.floor_max),
        "killed_by" => d.string(v, &mut f.killed_by),
        "picked_card" => d.string(v, &mut f.picked_card),
        "has_relic" => d.string(v, &mut f.has_relic),
        "source" => d.string(v, &mut f.source),
        _ => d.boolean(v, &mut f.playable_only),
    });
}

/// Go's unicode.ToUpper and ToLower map one rune to one rune; a character whose full
/// mapping is longer keeps the simple one, which here means itself.
pub fn go_upper(s: &str) -> String {
    s.chars()
        .map(|c| {
            let mut u = c.to_uppercase();
            match (u.next(), u.next()) {
                (Some(x), None) => x,
                _ => c,
            }
        })
        .collect()
}

pub fn go_lower(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c == '\u{130}' {
                return 'i';
            }
            let mut l = c.to_lowercase();
            match (l.next(), l.next()) {
                (Some(x), None) => x,
                _ => c,
            }
        })
        .collect()
}

fn trim_space(s: &str) -> String {
    String::from_utf8_lossy(rundb::trim_space(s.as_bytes())).into_owned()
}

/// normalizeID accepts "CARD.DEFY", "defy" or "Defy Thing" for prefix CARD.
pub fn normalize_id(prefix: &str, s: &str) -> String {
    let s = trim_space(s);
    if s.is_empty() {
        return String::new();
    }
    if s.contains('.') {
        return go_upper(&s);
    }
    format!("{prefix}.{}", go_upper(&trim_space(&s).replace(' ', "_")))
}

/// The local day's first or last second, for a strict YYYY-MM-DD.
pub fn local_day(s: &str, end_of_day: bool) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    if !digits(0..4) || !digits(5..7) || !digits(8..10) {
        return None;
    }
    let date = NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?;
    let date = if end_of_day { date.succ_opt()? } else { date };
    let t = Local
        .from_local_datetime(&date.and_hms_opt(0, 0, 0)?)
        .earliest()?
        .timestamp();
    Some(if end_of_day { t - 1 } else { t })
}

/// The filter as SQL conditions over runs r. playable_only is applied afterwards, since it
/// needs the disk.
pub fn build_where(f: &Filter) -> (String, Vec<Sv>) {
    let mut wheres: Vec<String> = Vec::new();
    let mut args: Vec<Sv> = Vec::new();
    if !f.character.is_empty() {
        wheres.push("r.character = ?".into());
        args.push(Sv::from(f.character.as_str()));
    }
    if let Some(v) = f.ascension_min {
        wheres.push("r.ascension >= ?".into());
        args.push(Sv::Int(v));
    }
    if let Some(v) = f.ascension_max {
        wheres.push("r.ascension <= ?".into());
        args.push(Sv::Int(v));
    }
    let outcomes: Vec<&String> = f
        .outcomes
        .iter()
        .flatten()
        .filter(|o| matches!(o.as_str(), "win" | "loss" | "abandoned" | "in_progress"))
        .collect();
    if !outcomes.is_empty() {
        wheres.push(format!(
            "r.outcome IN (?{})",
            ",?".repeat(outcomes.len() - 1)
        ));
        args.extend(outcomes.iter().map(|o| Sv::from(o.as_str())));
    }
    if let Some(v) = local_day(&f.date_from, false) {
        wheres.push("r.game_start_time >= ?".into());
        args.push(Sv::Int(v));
    }
    if let Some(v) = local_day(&f.date_to, true) {
        wheres.push("r.game_start_time <= ?".into());
        args.push(Sv::Int(v));
    }
    if let Some(v) = f.floor_min {
        wheres.push("r.floor_reached >= ?".into());
        args.push(Sv::Int(v));
    }
    if let Some(v) = f.floor_max {
        wheres.push("r.floor_reached <= ?".into());
        args.push(Sv::Int(v));
    }
    if !f.killed_by.is_empty() {
        wheres.push("r.killed_by = ?".into());
        args.push(Sv::from(f.killed_by.as_str()));
    }
    let c = normalize_id("CARD", &f.picked_card);
    if !c.is_empty() {
        wheres.push(
            "EXISTS (SELECT 1 FROM run_choices c WHERE c.game_start_time = r.game_start_time
			AND c.kind = 'card' AND c.was_picked = 1 AND c.item_id = ?)"
                .into(),
        );
        args.push(Sv::from(c));
    }
    let rl = normalize_id("RELIC", &f.has_relic);
    if !rl.is_empty() {
        wheres.push("EXISTS (SELECT 1 FROM run_relics x WHERE x.game_start_time = r.game_start_time AND x.relic_id = ?)".into());
        args.push(Sv::from(rl));
    }
    match f.source.as_str() {
        "recorded" => wheres.push("r.has_recording = 1".into()),
        "history_only" => wheres.push("r.has_recording = 0 AND r.has_history = 1".into()),
        _ => {}
    }
    if wheres.is_empty() {
        return (String::new(), Vec::new());
    }
    (format!(" WHERE {}", wheres.join(" AND ")), args)
}

/// One results-table row.
#[derive(Clone, Debug, Default)]
pub struct RunRow {
    pub game_start_time: i64,
    pub started_at: String,
    pub character: Option<String>,
    pub ascension: Option<i64>,
    pub outcome: Option<String>,
    pub floor: Option<i64>,
    pub killed_by: Option<String>,
    pub deck_size: Option<i64>,
    pub relic_count: Option<i64>,
    pub run_time_seconds: Option<i64>,
    pub damage_taken: Option<i64>,
    pub decisions: Option<i64>,
    pub game_version: Option<String>,
    pub sources: String,
    pub has_recording: bool,
    pub label: String,
    pub replay: Replayability,
}

impl RunRow {
    pub fn write_json(&self, w: &mut W) {
        let mut first = true;
        w.b.push(b'{');
        w.key(&mut first, "game_start_time");
        w.i64(self.game_start_time);
        w.key(&mut first, "started_at");
        w.str(&self.started_at);
        w.key(&mut first, "character");
        w.opt_str(&self.character);
        w.key(&mut first, "ascension");
        w.opt_i64(&self.ascension);
        w.key(&mut first, "outcome");
        w.opt_str(&self.outcome);
        w.key(&mut first, "floor");
        w.opt_i64(&self.floor);
        w.key(&mut first, "killed_by");
        w.opt_str(&self.killed_by);
        w.key(&mut first, "deck_size");
        w.opt_i64(&self.deck_size);
        w.key(&mut first, "relic_count");
        w.opt_i64(&self.relic_count);
        w.key(&mut first, "run_time_seconds");
        w.opt_i64(&self.run_time_seconds);
        w.key(&mut first, "damage_taken");
        w.opt_i64(&self.damage_taken);
        w.key(&mut first, "decisions");
        w.opt_i64(&self.decisions);
        w.key(&mut first, "game_version");
        w.opt_str(&self.game_version);
        w.key(&mut first, "sources");
        w.str(&self.sources);
        w.key(&mut first, "has_recording");
        w.boolean(self.has_recording);
        w.key(&mut first, "label");
        w.str(&self.label);
        self.replay.write_fields(w, &mut first);
        w.b.push(b'}');
    }
}

/// prettyID turns "CHARACTER.NECROBINDER" into "Necrobinder".
pub fn pretty_id(id: &str) -> String {
    let id = match id.find('.') {
        Some(i) => &id[i + 1..],
        None => id,
    };
    go_lower(id)
        .split('_')
        .map(|w| {
            let b = w.as_bytes();
            match b.first() {
                None => String::new(),
                Some(c) if c.is_ascii() => {
                    format!("{}{}", (*c as char).to_ascii_uppercase(), &w[1..])
                }
                Some(_) => {
                    let mut chars = w.chars();
                    let first = chars.next().unwrap();
                    format!("{}{}", go_upper(&first.to_string()), chars.as_str())
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The human label a playlist entry carries, for example "2026-10-15 Regent A10 WIN f49".
pub fn run_label(
    game_start_time: i64,
    character: Option<&str>,
    ascension: Option<i64>,
    outcome: Option<&str>,
    floor: Option<i64>,
) -> String {
    let mut parts = vec![crate::gotime::local_date(game_start_time)];
    if let Some(c) = character.filter(|c| !c.is_empty()) {
        parts.push(pretty_id(c));
    }
    if let Some(a) = ascension {
        parts.push(format!("A{a}"));
    }
    let o = match outcome {
        Some(o @ ("win" | "loss" | "abandoned")) => go_upper(o),
        _ => "UNFINISHED".to_string(),
    };
    parts.push(o);
    if let Some(f) = floor {
        parts.push(format!("f{f}"));
    }
    parts.join(" ")
}

const RUN_SELECT: &str = "
	SELECT r.game_start_time, r.started_at, r.character, r.ascension, r.outcome, r.floor_reached, r.killed_by,
	       r.run_time_seconds, r.game_version, r.sources, r.has_recording,
	       (SELECT count(*) FROM run_deck d WHERE d.game_start_time = r.game_start_time
	           AND d.player_id = (SELECT p.player_id FROM run_players p WHERE p.game_start_time = r.game_start_time ORDER BY p.ordinal LIMIT 1)),
	       (SELECT count(*) FROM run_relics x WHERE x.game_start_time = r.game_start_time
	           AND x.player_id = (SELECT p.player_id FROM run_players p WHERE p.game_start_time = r.game_start_time ORDER BY p.ordinal LIMIT 1)),
	       (SELECT sum(f.damage_taken) FROM run_floors f WHERE f.game_start_time = r.game_start_time
	           AND f.player_id = (SELECT p.player_id FROM run_players p WHERE p.game_start_time = r.game_start_time ORDER BY p.ordinal LIMIT 1)),
	       rec.canonical_decision_count, rec.header_ok, rec.snapshot_file_count, rec.game_commit, rec.game_version,
	       rec.model_id_hash, rec.recording_started_mid_run
	FROM runs r LEFT JOIN recordings rec USING (game_start_time)";

/// The runs matching f, newest first, with replayability.
pub fn query_runs(
    db: &Connection,
    f: &Filter,
    cur: &CurrentBuild,
    replays_dir: &str,
) -> Result<Vec<RunRow>> {
    let (wheres, args) = build_where(f);
    let sql = format!("{RUN_SELECT}{wheres} ORDER BY r.game_start_time DESC");
    let mut stmt = db.prepare(&sql)?;
    let names: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    let params: Vec<&dyn ToSql> = args.iter().map(|a| a as &dyn ToSql).collect();
    let mut rows = stmt.query(params.as_slice())?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let c = rundb::cols(r, names.len())?;
        let int = |i: usize| c[i].ni().map_err(|e| rundb::scan_err(i, &names[i], e));
        let gst = int(0)?.ok_or_else(|| {
            rundb::scan_err(
                0,
                &names[0],
                "converting NULL to int64 is unsupported".into(),
            )
        })?;
        let has_rec = int(10)?.ok_or_else(|| {
            rundb::scan_err(
                10,
                &names[10],
                "converting NULL to int64 is unsupported".into(),
            )
        })?;
        let mut row = RunRow {
            game_start_time: gst,
            started_at: c[1].ns().unwrap_or_default(),
            character: c[2].ns(),
            ascension: int(3)?,
            outcome: c[4].ns(),
            floor: int(5)?,
            killed_by: c[6].ns(),
            run_time_seconds: int(7)?,
            game_version: c[8].ns(),
            sources: c[9].ns().unwrap_or_default(),
            has_recording: has_rec != 0,
            ..Default::default()
        };
        let (deck, relics, damage) = (int(11)?, int(12)?, int(13)?);
        if deck.is_some_and(|d| d > 0) {
            row.deck_size = deck;
        }
        if relics.is_some_and(|d| d > 0) {
            row.relic_count = relics;
        }
        row.damage_taken = damage;
        row.decisions = int(14)?;
        row.label = run_label(
            row.game_start_time,
            row.character.as_deref(),
            row.ascension,
            row.outcome.as_deref(),
            row.floor,
        );
        let mut facts = RecordingFacts {
            has_recording: row.has_recording,
            header_ok: int(15)?.unwrap_or(0) != 0,
            snapshots: int(16)?.unwrap_or(0),
            commit: c[17].ns().unwrap_or_default(),
            version: c[18].ns().unwrap_or_default(),
            model_id_hash: c[19].ns().unwrap_or_default(),
            mid_run: int(20)?.unwrap_or(0) != 0,
            dir_exists: false,
        };
        if row.has_recording {
            facts.dir_exists = recording_dir_exists(replays_dir, row.game_start_time);
        }
        row.replay = check_replayable(&facts, cur);
        if f.playable_only && !row.replay.replayable {
            continue;
        }
        out.push(row);
    }
    Ok(out)
}

pub fn recording_dir_exists(replays_dir: &str, game_start_time: i64) -> bool {
    std::fs::metadata(gopath::os_path(&gopath::join2(
        replays_dir,
        &game_start_time.to_string(),
    )))
    .is_ok_and(|m| m.is_dir())
}

/// One choice in a filter dropdown or autocomplete list.
pub struct Opt {
    pub value: String,
    pub label: String,
    pub count: i64,
}

/// What the page needs to draw its filters.
pub struct Meta {
    pub characters: Vec<Opt>,
    pub killed_by: Vec<Opt>,
    /// Cards ever picked at a reward.
    pub cards: Vec<Opt>,
    /// Relics ever held at run end.
    pub relics: Vec<Opt>,
    pub ascension: [i64; 2],
    pub floor: [i64; 2],
    /// game_start_time min and max.
    pub date_range: [i64; 2],
    pub run_count: i64,
}

impl Meta {
    pub fn write_json(&self, w: &mut W) {
        let opts = |w: &mut W, list: &[Opt]| {
            w.b.push(b'[');
            for (i, o) in list.iter().enumerate() {
                if i > 0 {
                    w.b.push(b',');
                }
                let mut f = true;
                w.b.push(b'{');
                w.key(&mut f, "value");
                w.str(&o.value);
                w.key(&mut f, "label");
                w.str(&o.label);
                w.key(&mut f, "count");
                w.i64(o.count);
                w.b.push(b'}');
            }
            w.b.push(b']');
        };
        let pair = |w: &mut W, p: [i64; 2]| {
            w.b.push(b'[');
            w.i64(p[0]);
            w.b.push(b',');
            w.i64(p[1]);
            w.b.push(b']');
        };
        let mut first = true;
        w.b.push(b'{');
        w.key(&mut first, "characters");
        opts(w, &self.characters);
        w.key(&mut first, "killed_by");
        opts(w, &self.killed_by);
        w.key(&mut first, "cards");
        opts(w, &self.cards);
        w.key(&mut first, "relics");
        opts(w, &self.relics);
        w.key(&mut first, "ascension");
        pair(w, self.ascension);
        w.key(&mut first, "floor");
        pair(w, self.floor);
        w.key(&mut first, "date_range");
        pair(w, self.date_range);
        w.key(&mut first, "run_count");
        w.i64(self.run_count);
        w.b.push(b'}');
    }
}

fn options(db: &Connection, query: &str) -> Result<Vec<Opt>> {
    let mut out = Vec::new();
    for r in rundb::query_all(db, query, &[])? {
        let value = r[0].ns().ok_or_else(|| {
            rundb::scan_err(
                0,
                "value",
                "converting NULL to string is unsupported".into(),
            )
        })?;
        let count = r[1]
            .ni()
            .map_err(|e| rundb::scan_err(1, "count", e))?
            .unwrap_or(0);
        out.push(Opt {
            label: pretty_id(&value),
            value,
            count,
        });
    }
    Ok(out)
}

/// The filter vocabularies.
pub fn load_meta(db: &Connection) -> Result<Meta> {
    fn wrap(what: &'static str) -> impl Fn(rundb::Error) -> rundb::Error {
        move |e| rundb::Error(format!("{what}: {e}"))
    }
    let characters =
        options(db, "SELECT character, count(*) FROM runs WHERE character IS NOT NULL GROUP BY character ORDER BY count(*) DESC").map_err(wrap("characters"))?;
    let killed_by =
        options(db, "SELECT killed_by, count(*) FROM runs WHERE killed_by IS NOT NULL GROUP BY killed_by ORDER BY count(*) DESC").map_err(wrap("killed_by"))?;
    let cards = options(
        db,
        "SELECT item_id, count(DISTINCT game_start_time) FROM run_choices WHERE kind = 'card' AND was_picked = 1 AND item_id IS NOT NULL GROUP BY item_id ORDER BY item_id",
    )
    .map_err(wrap("cards"))?;
    let relics = options(db, "SELECT relic_id, count(DISTINCT game_start_time) FROM run_relics GROUP BY relic_id ORDER BY relic_id")
        .map_err(wrap("relics"))?;
    let r = rundb::query_one(
        db,
        "SELECT min(ascension), max(ascension), min(floor_reached), max(floor_reached),
		min(game_start_time), max(game_start_time), count(*) FROM runs",
        &[],
    )?
    .unwrap_or_default();
    let i = |n: usize| {
        r.get(n)
            .map(|c| c.ni().map(|v| v.unwrap_or(0)))
            .unwrap_or(Ok(0))
            .map_err(|e| rundb::scan_err(n, "", e))
    };
    Ok(Meta {
        characters,
        killed_by,
        cards,
        relics,
        ascension: [i(0)?, i(1)?],
        floor: [i(2)?, i(3)?],
        date_range: [i(4)?, i(5)?],
        run_count: i(6)?,
    })
}

/// Playlist entries (with fresh labels) for the given runs, keeping order and dropping
/// repeats, and the runs dropped because they have no replays/<game_start_time>/ directory.
/// A run missing from the database uses its label in `keep`, if any.
pub fn lookup_runs(
    db: &Connection,
    ids: &[i64],
    replays_dir: &str,
    keep: &HashMap<i64, String>,
) -> Result<(Vec<PlaylistRun>, Vec<i64>)> {
    let mut out = Vec::new();
    let mut dropped = Vec::new();
    let mut seen = HashSet::new();
    for &id in ids {
        if !seen.insert(id) {
            continue;
        }
        if !recording_dir_exists(replays_dir, id) {
            dropped.push(id);
            continue;
        }
        let row = rundb::query_one(
            db,
            "SELECT character, ascension, outcome, floor_reached FROM runs WHERE game_start_time = ?",
            &[&id],
        )?;
        let (mut character, mut ascension, mut outcome, mut floor) = (None, None, None, None);
        match row {
            None => {
                if let Some(l) = keep.get(&id).filter(|l| !l.is_empty()) {
                    out.push(PlaylistRun {
                        game_start_time: id,
                        label: l.clone(),
                    });
                    continue;
                }
            }
            Some(r) => {
                character = r[0].ns();
                ascension = r[1].ni().map_err(|e| rundb::scan_err(1, "ascension", e))?;
                outcome = r[2].ns();
                floor = r[3]
                    .ni()
                    .map_err(|e| rundb::scan_err(3, "floor_reached", e))?;
            }
        }
        out.push(PlaylistRun {
            game_start_time: id,
            label: run_label(
                id,
                character.as_deref(),
                ascension,
                outcome.as_deref(),
                floor,
            ),
        });
    }
    Ok((out, dropped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_where_matches_go() {
        let f = Filter {
            character: "CHARACTER.REGENT".into(),
            ascension_min: Some(5),
            ascension_max: Some(10),
            outcomes: Some(vec!["win".into(), "bogus".into(), "loss".into()]),
            picked_card: "defy".into(),
            has_relic: "Winged Boots".into(),
            source: "recorded".into(),
            ..Default::default()
        };
        let (w, args) = build_where(&f);
        for frag in [
            "r.character = ?",
            "r.ascension >= ?",
            "r.ascension <= ?",
            "r.outcome IN (?,?)",
            "run_choices",
            "run_relics",
            "r.has_recording = 1",
        ] {
            assert!(w.contains(frag), "missing {frag:?} in {w}");
        }
        assert_eq!(
            args,
            vec![
                Sv::from("CHARACTER.REGENT"),
                Sv::Int(5),
                Sv::Int(10),
                Sv::from("win"),
                Sv::from("loss"),
                Sv::from("CARD.DEFY"),
                Sv::from("RELIC.WINGED_BOOTS")
            ]
        );
        let (w, a) = build_where(&Filter::default());
        assert!(w.is_empty() && a.is_empty());
    }

    #[test]
    fn run_label_matches_go() {
        let st = Local
            .with_ymd_and_hms(2026, 10, 15, 12, 0, 0)
            .unwrap()
            .timestamp();
        assert_eq!(
            run_label(
                st,
                Some("CHARACTER.REGENT"),
                Some(10),
                Some("win"),
                Some(49)
            ),
            "2026-10-15 Regent A10 WIN f49"
        );
        assert_eq!(
            run_label(st, None, None, None, None),
            "2026-10-15 UNFINISHED"
        );
        assert_eq!(pretty_id("CHARACTER.THE_SILENT"), "The Silent");
    }

    #[test]
    fn local_days_are_strict() {
        assert!(local_day("2026-02-30", false).is_none());
        assert!(local_day("2026-2-3", false).is_none());
        assert!(local_day("", false).is_none());
        let from = local_day("2026-10-15", false).unwrap();
        let to = local_day("2026-10-15", true).unwrap();
        assert_eq!(to - from, 86_399);
    }
}
