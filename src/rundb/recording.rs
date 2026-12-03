//! SpireLens run recordings: replays/<start_time>/ (docs/run-recording.md).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read};

use super::ingest::{Ingester, SourceReport, exec, int_col, load_sources, put_source, sha256_hex};
use super::spirelens::{TakenOver, dec_taken_over};
use super::{Error, Result, Sv, null_string, path_err, raw_json};
use crate::gojson::{self, Dec, Val, W};
use crate::gopath;
use crate::replayformat::{
    self, EV_COMBAT_REPLAY_FILE, EV_LOAD, EV_RUN_END, EV_SAVE_POINT, LogEntry,
};

const T_GAME: &str = "struct { Version *string \"json:\\\"version\\\"\"; Commit *string \"json:\\\"commit\\\"\"; ReleaseDate *string \"json:\\\"release_date\\\"\"; MainAssemblyHash json.Number \"json:\\\"main_assembly_hash\\\"\"; ModelIDHash json.Number \"json:\\\"model_id_hash\\\"\" }";
const T_HEADER_PLAYER: &str = "struct { NetID json.Number \"json:\\\"net_id\\\"\"; Character *string \"json:\\\"character\\\"\" }";
const T_CONTEXT: &str = "struct { Floor *int64 \"json:\\\"floor\\\"\"; Act *int64 \"json:\\\"act\\\"\"; Coord *string \"json:\\\"coord\\\"\"; InCombat *bool \"json:\\\"in_combat\\\"\"; RunTime json.Number \"json:\\\"run_time\\\"\" }";
const T_NET_STATE: &str = "struct { Form *string \"json:\\\"form\\\"\" }";
const T_PLAYERS_ONLY: &str = "struct { Players json.RawMessage \"json:\\\"players\\\"\" }";

#[derive(Default)]
struct Game {
    version: Option<String>,
    commit: Option<String>,
    release_date: Option<String>,
    main_assembly_hash: String,
    model_id_hash: String,
}

#[derive(Default)]
struct HeaderPlayer {
    net_id: String,
    character: Option<String>,
}

/// header.json (ReplayHeader in Core/Replay/ReplayStorage.cs).
#[derive(Default)]
struct RecordingHeader {
    format_version: Option<i64>,
    decisions_format_version: Option<i64>,
    game_start_time: Option<i64>,
    spirelens_run_id: Option<String>,
    created_at_utc: Option<String>,
    updated_at_utc: Option<String>,
    recording_started_mid_run: Option<bool>,
    taken_over: Option<TakenOver>,
    game: Option<Game>,
    mods: Vec<u8>,
    spirelens_version: Option<String>,
    spirelens_core_build: Option<String>,
    net_type: Option<String>,
    seed_string: Option<String>,
    seed_hash: String,
    players: Option<Vec<HeaderPlayer>>,
    players_raw: Vec<u8>,
    ascension: Option<i64>,
    game_mode: Option<String>,
    modifiers: Vec<u8>,
    daily_time_utc: Option<String>,
    outcome: Option<String>,
    ended_at_utc: Option<String>,
    final_floor: Option<i64>,
}

fn dec_header(d: &mut Dec, v: &Val, h: &mut RecordingHeader) {
    const FIELDS: &[&str] = &[
        "format_version",
        "decisions_format_version",
        "game_start_time",
        "spirelens_run_id",
        "created_at_utc",
        "updated_at_utc",
        "recording_started_mid_run",
        "taken_over",
        "game",
        "mods",
        "spirelens_version",
        "spirelens_core_build",
        "net_type",
        "seed_string",
        "seed_hash",
        "players",
        "ascension",
        "game_mode",
        "modifiers",
        "daily_time_utc",
        "outcome",
        "ended_at_utc",
        "final_floor",
    ];
    d.object(
        v,
        "recordingHeader",
        "rundb.recordingHeader",
        FIELDS,
        |d, f, v| match f {
            "format_version" => d.opt_i64(v, &mut h.format_version),
            "decisions_format_version" => d.opt_i64(v, &mut h.decisions_format_version),
            "game_start_time" => d.opt_i64(v, &mut h.game_start_time),
            "spirelens_run_id" => d.opt_string(v, &mut h.spirelens_run_id),
            "created_at_utc" => d.opt_string(v, &mut h.created_at_utc),
            "updated_at_utc" => d.opt_string(v, &mut h.updated_at_utc),
            "recording_started_mid_run" => d.opt_bool(v, &mut h.recording_started_mid_run),
            "taken_over" => dec_taken_over(d, v, &mut h.taken_over),
            "game" => {
                if !Dec::allocates(v) {
                    h.game = None;
                    return;
                }
                let g = h.game.get_or_insert_with(Game::default);
                d.object(
                    v,
                    "",
                    T_GAME,
                    &[
                        "version",
                        "commit",
                        "release_date",
                        "main_assembly_hash",
                        "model_id_hash",
                    ],
                    |d, f, v| match f {
                        "version" => d.opt_string(v, &mut g.version),
                        "commit" => d.opt_string(v, &mut g.commit),
                        "release_date" => d.opt_string(v, &mut g.release_date),
                        "main_assembly_hash" => d.number(v, &mut g.main_assembly_hash),
                        _ => d.number(v, &mut g.model_id_hash),
                    },
                );
            }
            "mods" => h.mods = d.raw(v),
            "spirelens_version" => d.opt_string(v, &mut h.spirelens_version),
            "spirelens_core_build" => d.opt_string(v, &mut h.spirelens_core_build),
            "net_type" => d.opt_string(v, &mut h.net_type),
            "seed_string" => d.opt_string(v, &mut h.seed_string),
            "seed_hash" => d.number(v, &mut h.seed_hash),
            "players" => d.slice(
                v,
                &mut h.players,
                &format!("[]{T_HEADER_PLAYER}"),
                |d, v, p: &mut HeaderPlayer| {
                    d.object(
                        v,
                        "",
                        T_HEADER_PLAYER,
                        &["net_id", "character"],
                        |d, f, v| match f {
                            "net_id" => d.number(v, &mut p.net_id),
                            _ => d.opt_string(v, &mut p.character),
                        },
                    )
                },
            ),
            "ascension" => d.opt_i64(v, &mut h.ascension),
            "game_mode" => d.opt_string(v, &mut h.game_mode),
            "modifiers" => h.modifiers = d.raw(v),
            "daily_time_utc" => d.opt_string(v, &mut h.daily_time_utc),
            "outcome" => d.opt_string(v, &mut h.outcome),
            "ended_at_utc" => d.opt_string(v, &mut h.ended_at_utc),
            _ => d.opt_i64(v, &mut h.final_floor),
        },
    );
}

#[derive(Default)]
struct Context {
    floor: Option<i64>,
    act: Option<i64>,
    coord: Option<String>,
    in_combat: Option<bool>,
    run_time: String,
}

/// One decisions/*.jsonl record (DecisionFormat.FormatRecord). The big payloads stay raw and
/// are stored as JSON text.
#[derive(Default)]
struct DecisionRecord {
    format_version: Option<i64>,
    dseq: Option<i64>,
    event_seq: Option<i64>,
    event_type: Option<String>,
    anchor_save_seq: Option<i64>,
    t: Option<String>,
    kind: Option<String>,
    phase: Option<String>,
    player: String,
    context: Option<Context>,
    chosen: Vec<u8>,
    chosen_index: Option<i64>,
    chosen_indexes: Vec<u8>,
    options: Option<Vec<Vec<u8>>>,
    options_complete: Option<bool>,
    selection: Vec<u8>,
    state: Vec<u8>,
    hidden: Vec<u8>,
    net_state: Option<Option<String>>,
    notes: Vec<u8>,
}

fn dec_decision(d: &mut Dec, v: &Val, r: &mut DecisionRecord) {
    const FIELDS: &[&str] = &[
        "format_version",
        "dseq",
        "event_seq",
        "event_type",
        "anchor_save_seq",
        "t",
        "kind",
        "phase",
        "player",
        "context",
        "chosen",
        "chosen_index",
        "chosen_indexes",
        "options",
        "options_complete",
        "selection",
        "state",
        "hidden",
        "net_state",
        "notes",
    ];
    d.object(
        v,
        "decisionRecord",
        "rundb.decisionRecord",
        FIELDS,
        |d, f, v| match f {
            "format_version" => d.opt_i64(v, &mut r.format_version),
            "dseq" => d.opt_i64(v, &mut r.dseq),
            "event_seq" => d.opt_i64(v, &mut r.event_seq),
            "event_type" => d.opt_string(v, &mut r.event_type),
            "anchor_save_seq" => d.opt_i64(v, &mut r.anchor_save_seq),
            "t" => d.opt_string(v, &mut r.t),
            "kind" => d.opt_string(v, &mut r.kind),
            "phase" => d.opt_string(v, &mut r.phase),
            "player" => d.number(v, &mut r.player),
            "context" => {
                if !Dec::allocates(v) {
                    r.context = None;
                    return;
                }
                let c = r.context.get_or_insert_with(Context::default);
                d.object(
                    v,
                    "",
                    T_CONTEXT,
                    &["floor", "act", "coord", "in_combat", "run_time"],
                    |d, f, v| match f {
                        "floor" => d.opt_i64(v, &mut c.floor),
                        "act" => d.opt_i64(v, &mut c.act),
                        "coord" => d.opt_string(v, &mut c.coord),
                        "in_combat" => d.opt_bool(v, &mut c.in_combat),
                        _ => d.number(v, &mut c.run_time),
                    },
                );
            }
            "chosen" => r.chosen = d.raw(v),
            "chosen_index" => d.opt_i64(v, &mut r.chosen_index),
            "chosen_indexes" => r.chosen_indexes = d.raw(v),
            "options" => {
                let src = d.src;
                d.slice(
                    v,
                    &mut r.options,
                    "[]json.RawMessage",
                    |_, v, slot: &mut Vec<u8>| *slot = v.raw(src).to_vec(),
                )
            }
            "options_complete" => d.opt_bool(v, &mut r.options_complete),
            "selection" => r.selection = d.raw(v),
            "state" => r.state = d.raw(v),
            "hidden" => r.hidden = d.raw(v),
            "net_state" => {
                if !Dec::allocates(v) {
                    r.net_state = None;
                    return;
                }
                let form = r.net_state.get_or_insert(None);
                d.object(v, "", T_NET_STATE, &["form"], |d, _, v| {
                    d.opt_string(v, form)
                });
            }
            _ => r.notes = d.raw(v),
        },
    );
}

#[derive(Default)]
struct EventPayload {
    outcome: Option<String>,
    reason: Option<String>,
    reused: Option<bool>,
    floor: Option<i64>,
    act: Option<i64>,
    file: Option<String>,
    bytes: Option<i64>,
    snapshot: Option<String>,
}

/// The payload of an event, read leniently: a mistyped field is left as Go's decode left it.
fn payload_of(e: &LogEntry) -> EventPayload {
    let mut p = EventPayload::default();
    let Some(data) = &e.data else { return p };
    if data.is_empty() {
        return p;
    }
    let Ok(v) = gojson::parse(data) else { return p };
    let mut d = Dec::new(data);
    const FIELDS: &[&str] = &[
        "outcome", "reason", "reused", "floor", "act", "file", "bytes", "snapshot",
    ];
    d.object(
        &v,
        "eventPayload",
        "rundb.eventPayload",
        FIELDS,
        |d, f, v| match f {
            "outcome" => d.opt_string(v, &mut p.outcome),
            "reason" => d.opt_string(v, &mut p.reason),
            "reused" => d.opt_bool(v, &mut p.reused),
            "floor" => d.opt_i64(v, &mut p.floor),
            "act" => d.opt_i64(v, &mut p.act),
            "file" => d.opt_string(v, &mut p.file),
            "bytes" => d.opt_i64(v, &mut p.bytes),
            _ => d.opt_string(v, &mut p.snapshot),
        },
    );
    p
}

/// The event types whose payload the importer reads; the rest drop their data right after
/// the envelope parse to bound memory.
fn keeps_data(t: &str) -> bool {
    matches!(
        t,
        EV_SAVE_POINT | EV_LOAD | EV_COMBAT_REPLAY_FILE | EV_RUN_END
    )
}

struct SegmentFile {
    name: String,
    anchor: i64,
    /// 0 for s<anchor>.jsonl[.gz], n for s<anchor>.<n>.jsonl.gz.
    part: i64,
    plain: bool,
}

/// The reopened-part number of "s000301.2.jsonl.gz".
fn parse_segment_part(name: &str) -> i64 {
    let rest = name.strip_prefix('s').unwrap_or(name);
    let parts: Vec<&str> = rest.split('.').collect();
    if parts.len() >= 3
        && let Some(n) = gojson::go_parse_int(parts[1])
    {
        return n;
    }
    0
}

fn list_segments(dir: &str) -> std::result::Result<Vec<SegmentFile>, String> {
    let entries = match super::read_dir(dir) {
        Ok(e) => e,
        Err(e) if super::not_exist(&e) => return Ok(Vec::new()),
        Err(e) => return Err(super::read_dir_err(dir, &e)),
    };
    let mut segs = Vec::new();
    for ent in entries {
        let name = ent.name;
        if ent.is_dir || !(name.ends_with(".jsonl") || name.ends_with(".jsonl.gz")) {
            continue;
        }
        let anchor = replayformat::parse_segment_anchor(&name);
        if anchor < 0 {
            continue;
        }
        let part = parse_segment_part(&name);
        let plain = name.ends_with(".jsonl");
        segs.push(SegmentFile {
            name,
            anchor,
            part,
            plain,
        });
    }
    // Anchor order, then closed parts in part order, then the still-open plain segment.
    segs.sort_by(|a, b| {
        a.anchor
            .cmp(&b.anchor)
            .then(a.plain.cmp(&b.plain))
            .then(a.part.cmp(&b.part))
            .then(a.name.cmp(&b.name))
    });
    Ok(segs)
}

/// A recording directory's fingerprint: every file's (path, size, mtime), so an unchanged
/// directory is not re-read. Also the total size and the newest mtime.
fn recording_manifest(dir: &str) -> std::result::Result<(String, i64, i64), String> {
    let mut lines = Vec::new();
    let mut total = 0i64;
    let mut max_mtime = 0i64;
    fn walk(
        dir: &str,
        rel: &str,
        lines: &mut Vec<String>,
        total: &mut i64,
        max: &mut i64,
    ) -> std::result::Result<(), String> {
        let entries = super::read_dir(dir).map_err(|e| super::read_dir_err(dir, &e))?;
        for ent in entries {
            let path = gopath::join2(dir, &ent.name);
            let r = if rel.is_empty() {
                ent.name.clone()
            } else {
                format!("{rel}/{}", ent.name)
            };
            if ent.is_dir {
                walk(&path, &r, lines, total, max)?;
                continue;
            }
            let m = ent
                .entry
                .metadata()
                .map_err(|e| path_err("stat", &path, &e))?;
            let (size, mtime) = super::ingest::size_mtime(&m);
            lines.push(format!("{r}\t{size}\t{mtime}"));
            *total += size;
            if mtime > *max {
                *max = mtime;
            }
        }
        Ok(())
    }
    walk(dir, "", &mut lines, &mut total, &mut max_mtime)?;
    lines.sort();
    Ok((sha256_hex(lines.join("\n").as_bytes()), total, max_mtime))
}

pub fn ingest_recordings(ing: &mut Ingester, root: &str, rep: &mut SourceReport) -> Result<()> {
    let prior = load_sources(ing.db, "recording")?;
    let entries = match super::read_dir(root) {
        Ok(e) => e,
        Err(e) => {
            ing.warnf(format!(
                "recordings: cannot list {root}: {}",
                super::read_dir_err(root, &e)
            ));
            return Ok(());
        }
    };
    for ent in entries {
        if !ent.is_dir {
            continue;
        }
        let Some(st) = gojson::go_parse_int(&ent.name) else {
            rep.note("ignored_non_run_dirs", 1);
            continue;
        };
        rep.seen += 1;
        let dir = gopath::join2(root, &ent.name);
        let (fp, size, mtime) = match recording_manifest(&dir) {
            Ok(m) => m,
            Err(e) => {
                ing.warnf(format!("recordings: cannot scan {dir}: {e}"));
                rep.failed += 1;
                continue;
            }
        };
        if let Some(p) = prior.get(&dir)
            && !ing.opts.force
            && p.fingerprint == fp
            && p.status == "ok"
        {
            rep.unchanged += 1;
            continue;
        }
        ingest_recording(ing, st, &dir, &fp, size, mtime, rep)
            .map_err(|e| Error(format!("{dir}: {e}")))?;
        rep.ingested += 1;
    }
    Ok(())
}

/// Calls `f` with each newline-ended line of `r` (a last line without one too), with no
/// length limit; Err is the read error that stopped it, after the bytes before it were given.
fn read_lines(
    r: impl Read,
    mut f: impl FnMut(&[u8]) -> Result<()>,
) -> std::result::Result<std::result::Result<(), String>, Error> {
    let mut br = BufReader::with_capacity(256 * 1024, r);
    let mut line = Vec::new();
    loop {
        line.clear();
        match br.read_until(b'\n', &mut line) {
            Ok(0) => return Ok(Ok(())),
            Ok(_) => f(&line)?,
            Err(e) => {
                if !line.is_empty() {
                    f(&line)?;
                }
                return Ok(Err(read_err_text(&e)));
            }
        }
    }
}

/// The text Go's readers gave for a stream that stopped early.
fn read_err_text(e: &std::io::Error) -> String {
    let text = super::os_text(e);
    match e.kind() {
        std::io::ErrorKind::UnexpectedEof => "unexpected EOF".to_string(),
        _ if text.contains("checksum") => "gzip: invalid checksum".to_string(),
        _ if text.contains("gzip header") => "gzip: invalid header".to_string(),
        _ => text,
    }
}

fn is_blank(b: &[u8]) -> bool {
    super::trim_space(b).is_empty()
}

fn ingest_recording(
    ing: &mut Ingester,
    st: i64,
    dir: &str,
    fingerprint: &str,
    size: i64,
    mtime: i64,
    rep: &mut SourceReport,
) -> Result<()> {
    // ---- header
    let mut header = RecordingHeader::default();
    let mut header_ok = false;
    let mut header_raw: Vec<u8> = Vec::new();
    let header_path = gopath::join2(dir, "header.json");
    match fs::read(gopath::os_path(&header_path)) {
        Err(e) => {
            ing.warnf(format!(
                "recordings: {dir}: no readable header.json: {}",
                path_err("open", &header_path, &e)
            ));
            rep.note("missing_header", 1);
        }
        Ok(b) => {
            let decoded = gojson::parse(&b).and_then(|v| {
                let mut d = Dec::new(&b);
                dec_header(&mut d, &v, &mut header);
                d.finish().map(|_| v)
            });
            match decoded {
                Err(e) => {
                    ing.warnf(format!("recordings: {dir}: malformed header.json: {e}"));
                    rep.note("malformed_header", 1);
                }
                Ok(v) => {
                    header_ok = true;
                    if let Some(gst) = header.game_start_time
                        && gst != st
                    {
                        ing.warnf(format!(
                            "recordings: {dir}: header game_start_time {gst} disagrees with the directory name; keyed by the directory"
                        ));
                    }
                    let mut d = Dec::new(&b);
                    let mut players = Vec::new();
                    d.object(&v, "", T_PLAYERS_ONLY, &["players"], |d, _, v| {
                        players = d.raw(v)
                    });
                    header.players_raw = players;
                    header_raw = b;
                }
            }
        }
    }

    // ---- events.jsonl: envelope only, streamed
    let mut log: Vec<LogEntry> = Vec::new();
    let mut torn = 0i64;
    let events_path = gopath::join2(dir, "events.jsonl");
    match fs::File::open(gopath::os_path(&events_path)) {
        Err(e) => {
            ing.warnf(format!(
                "recordings: {dir}: no readable events.jsonl: {}",
                path_err("open", &events_path, &e)
            ));
            rep.note("missing_events", 1);
        }
        Ok(f) => {
            let res = read_lines(f, |line| {
                match replayformat::parse_envelope(line) {
                    None => {
                        if !is_blank(line) {
                            torn += 1;
                        }
                    }
                    Some(mut entry) => {
                        if !keeps_data(&entry.typ) {
                            entry.data = None;
                        }
                        log.push(entry);
                    }
                }
                Ok(())
            })?;
            if let Err(e) = res {
                ing.warnf(format!(
                    "recordings: {dir}: events.jsonl read stopped early: {}",
                    path_err("read", &events_path, &std::io::Error::other(e))
                ));
            }
        }
    }
    if torn > 0 {
        rep.note("torn_event_lines", torn);
        ing.warnf(format!(
            "recordings: {dir}: skipped {torn} unparsable events.jsonl line(s)"
        ));
    }

    let timeline = replayformat::build_canonical_timeline(&log);
    let canonical: HashSet<i64> = timeline.canonical_seqs();
    let mut by_seq: HashMap<i64, &LogEntry> = HashMap::with_capacity(log.len());
    for e in &log {
        by_seq.entry(e.seq).or_insert(e);
    }

    // Canonical outcome: the last run_end on the canonical path.
    let mut canonical_outcome: Option<String> = None;
    let mut max_floor: Option<i64> = None;
    for e in &timeline.canonical {
        if e.typ == EV_RUN_END
            && let Some(o) = payload_of(e).outcome
        {
            canonical_outcome = Some(o);
        }
        if let Some(f) = e.floor
            && max_floor.is_none_or(|m| f > m)
        {
            max_floor = Some(f);
        }
    }

    let mut type_totals: BTreeMap<&str, (i64, i64)> = BTreeMap::new();
    for e in &log {
        let c = type_totals.entry(e.typ.as_str()).or_insert((0, 0));
        c.0 += 1;
        if canonical.contains(&e.seq) {
            c.1 += 1;
        }
    }

    let count_files = |sub: &str| -> i64 {
        match super::read_dir(&gopath::join2(dir, sub)) {
            Ok(entries) => entries.iter().filter(|e| !e.is_dir).count() as i64,
            Err(_) => 0,
        }
    };

    let decisions_dir = gopath::join2(dir, "decisions");
    let segments = match list_segments(&decisions_dir) {
        Ok(s) => s,
        Err(e) => {
            ing.warnf(format!("recordings: {dir}: cannot list decisions: {e}"));
            Vec::new()
        }
    };

    let tx = ing.db.unchecked_transaction()?;
    for table in [
        "recordings",
        "recording_event_counts",
        "recording_branches",
        "recording_save_points",
        "recording_combats",
        "decisions",
    ] {
        exec(
            &tx,
            &format!("DELETE FROM {table} WHERE game_start_time = ?"),
            &[Sv::Int(st)],
        )?;
    }

    // ---- decisions, streamed segment by segment
    let mut seen_dseq: HashSet<i64> = HashSet::new();
    let mut torn_decisions = 0i64;
    for seg in &segments {
        let path = gopath::join2(&decisions_dir, &seg.name);
        let f = match fs::File::open(gopath::os_path(&path)) {
            Ok(f) => f,
            Err(e) => {
                ing.warnf(format!(
                    "recordings: cannot open {path}: {}",
                    path_err("open", &path, &e)
                ));
                rep.note("unreadable_decision_segments", 1);
                continue;
            }
        };
        let reader: Box<dyn Read> = if seg.plain {
            Box::new(f)
        } else {
            match open_gzip(f) {
                Ok(r) => r,
                Err(e) => {
                    ing.warnf(format!("recordings: {path} is not a readable gzip: {e}"));
                    rep.note("unreadable_decision_segments", 1);
                    continue;
                }
            }
        };
        let seg_name = seg.name.clone();
        let read_res = read_lines(reader, |line| {
            if is_blank(line) {
                return Ok(());
            }
            let mut rec = DecisionRecord::default();
            let ok = gojson::parse(line)
                .and_then(|v| {
                    let mut d = Dec::new(line);
                    dec_decision(&mut d, &v, &mut rec);
                    d.finish()
                })
                .is_ok();
            let Some(dseq) = rec.dseq.filter(|_| ok) else {
                torn_decisions += 1;
                return Ok(());
            };
            if !seen_dseq.insert(dseq) {
                // A later part of the same dseq replaces the earlier row.
                rep.note("duplicate_decision_records", 1);
            }
            let (mut is_canonical, mut found) = (false, false);
            if let Some(es) = rec.event_seq {
                is_canonical = canonical.contains(&es);
                found = by_seq.contains_key(&es);
            }
            let (mut floor, mut act, mut in_combat, mut coord, mut run_time) =
                (Sv::Null, Sv::Null, Sv::Null, Sv::Null, Sv::Null);
            if let Some(c) = &rec.context {
                floor = Sv::from(c.floor);
                act = Sv::from(c.act);
                in_combat = Sv::from(c.in_combat);
                coord = Sv::from(&c.coord);
                run_time = super::number_value(&c.run_time);
            }
            let net_form = match &rec.net_state {
                Some(form) => Sv::from(form),
                None => Sv::Null,
            };
            let options_json = match &rec.options {
                Some(opts) => {
                    let mut w = W::new(true);
                    w.b.push(b'[');
                    for (i, o) in opts.iter().enumerate() {
                        if i > 0 {
                            w.b.push(b',');
                        }
                        w.raw(o);
                    }
                    w.b.push(b']');
                    Sv::Text(w.b)
                }
                None => Sv::Null,
            };
            exec(
                &tx,
                "
		INSERT OR REPLACE INTO decisions (game_start_time, dseq, event_seq, event_type, anchor_save_seq, segment_file,
			format_version, t, kind, phase, player, floor, act, coord, in_combat, run_time, canonical, event_found,
			chosen_index, chosen_indexes_json, option_count, options_complete, chosen_json, options_json,
			selection_json, state_json, hidden_json, notes_json, net_state_form)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                &[
                    Sv::Int(st),
                    Sv::Int(dseq),
                    Sv::from(rec.event_seq),
                    Sv::from(&rec.event_type),
                    Sv::from(rec.anchor_save_seq),
                    Sv::from(seg_name.as_str()),
                    Sv::from(rec.format_version),
                    Sv::from(&rec.t),
                    Sv::from(&rec.kind),
                    Sv::from(&rec.phase),
                    super::number_value(&rec.player),
                    floor,
                    act,
                    coord,
                    in_combat,
                    run_time,
                    Sv::from(is_canonical),
                    Sv::from(found),
                    Sv::from(rec.chosen_index),
                    raw_json(&rec.chosen_indexes),
                    Sv::from(rec.options.as_ref().map_or(0, Vec::len)),
                    Sv::from(rec.options_complete),
                    raw_json(&rec.chosen),
                    options_json,
                    raw_json(&rec.selection),
                    raw_json(&rec.state),
                    raw_json(&rec.hidden),
                    raw_json(&rec.notes),
                    net_form,
                ],
            )
        })?;
        if let Err(e) = read_res {
            // A truncated gzip (crash mid-close) keeps the records read so far.
            ing.warnf(format!(
                "recordings: {path}: read stopped early, kept the records before it: {e}"
            ));
            rep.note("truncated_decision_segments", 1);
        }
    }
    if torn_decisions > 0 {
        rep.note("torn_decision_lines", torn_decisions);
        ing.warnf(format!(
            "recordings: {dir}: skipped {torn_decisions} unparsable decision line(s)"
        ));
    }

    let counts = super::query_one(
        &tx,
        "SELECT count(*), coalesce(sum(canonical), 0) FROM decisions WHERE game_start_time = ?",
        &[&st],
    )?
    .unwrap_or_default();
    let decision_count = int_col(&counts[0], 0, "count(*)")?;
    let canonical_decisions = int_col(&counts[1], 1, "coalesce(sum(canonical), 0)")?;

    // ---- branches
    let mut death_undone = false;
    for (i, b) in timeline.branches.iter().enumerate() {
        let reason = match by_seq.get(&b.load_seq) {
            Some(load) => Sv::from(&payload_of(load).reason),
            None => Sv::Null,
        };
        let (first, last) = match (b.abandoned_seqs.first(), b.abandoned_seqs.last()) {
            (Some(f), Some(l)) => (Sv::Int(*f), Sv::Int(*l)),
            _ => (Sv::Null, Sv::Null),
        };
        let mut abandoned_decisions = 0i64;
        let mut cut_run_end = Sv::Null;
        for s in &b.abandoned_seqs {
            let Some(e) = by_seq.get(s) else { continue };
            if e.dseq.is_some() {
                abandoned_decisions += 1;
            }
            if e.typ == EV_RUN_END {
                death_undone = true;
                cut_run_end = match payload_of(e).outcome {
                    Some(o) => Sv::from(o),
                    None => Sv::from("unknown"),
                };
            }
        }
        exec(
            &tx,
            "
			INSERT INTO recording_branches (game_start_time, ordinal, anchor_seq, load_seq, load_reason, abandoned_events,
				first_abandoned_seq, last_abandoned_seq, abandoned_decisions, cut_run_end)
			VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Sv::Int(st),
                Sv::from(i),
                Sv::from(b.anchor_seq),
                Sv::Int(b.load_seq),
                reason,
                Sv::from(b.abandoned_seqs.len()),
                first,
                last,
                Sv::Int(abandoned_decisions),
                cut_run_end,
            ],
        )?;
    }

    // ---- save points and combats
    for e in &log {
        let is_canonical = canonical.contains(&e.seq);
        match e.typ.as_str() {
            EV_SAVE_POINT => {
                let p = payload_of(e);
                exec(
                    &tx,
                    "
				INSERT OR REPLACE INTO recording_save_points (game_start_time, seq, t, key, snapshot, reused, floor, act, canonical)
				VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    &[
                        Sv::Int(st),
                        Sv::Int(e.seq),
                        null_string(&e.t),
                        Sv::from(&e.key),
                        Sv::from(&e.snapshot),
                        Sv::from(p.reused),
                        Sv::from(p.floor),
                        Sv::from(p.act),
                        Sv::from(is_canonical),
                    ],
                )?;
            }
            EV_COMBAT_REPLAY_FILE => {
                let p = payload_of(e);
                exec(
                    &tx,
                    "
				INSERT OR REPLACE INTO recording_combats (game_start_time, seq, file, bytes, floor, canonical)
				VALUES (?, ?, ?, ?, ?, ?)",
                    &[
                        Sv::Int(st),
                        Sv::Int(e.seq),
                        Sv::from(&p.file),
                        Sv::from(p.bytes),
                        Sv::from(e.floor),
                        Sv::from(is_canonical),
                    ],
                )?;
            }
            _ => {}
        }
    }

    for (t, (total, canon)) in &type_totals {
        exec(
            &tx,
            "
			INSERT INTO recording_event_counts (game_start_time, type, total, canonical) VALUES (?, ?, ?, ?)",
            &[Sv::Int(st), Sv::from(*t), Sv::Int(*total), Sv::Int(*canon)],
        )?;
    }

    // ---- the recording row
    let (mut game_version, mut game_commit, mut release_date, mut asm_hash, mut model_hash) =
        (Sv::Null, Sv::Null, Sv::Null, Sv::Null, Sv::Null);
    if let Some(g) = &header.game {
        game_version = Sv::from(&g.version);
        game_commit = Sv::from(&g.commit);
        release_date = Sv::from(&g.release_date);
        asm_hash = null_string(&g.main_assembly_hash);
        model_hash = null_string(&g.model_id_hash);
    }
    let players: &[HeaderPlayer] = header.players.as_deref().unwrap_or(&[]);
    let character = players.first().map_or(Sv::Null, |p| Sv::from(&p.character));
    let header_json = if header_ok {
        Sv::Text(header_raw)
    } else {
        Sv::Null
    };
    let (taken_from, taken_floor) = match &header.taken_over {
        Some(t) => (Sv::from(t.from_game_start_time), Sv::from(t.from_floor)),
        None => (Sv::Null, Sv::Null),
    };
    exec(
        &tx,
        "
		INSERT INTO recordings (game_start_time, dir, header_ok, format_version, decisions_format_version, spirelens_run_id,
			created_at, updated_at, recording_started_mid_run, game_version, game_commit, game_release_date,
			main_assembly_hash, model_id_hash, spirelens_version, spirelens_core_build, net_type, seed_string, seed_hash,
			character, player_count, ascension, game_mode, daily_time_utc, header_outcome, ended_at, final_floor,
			canonical_outcome, death_undone, max_canonical_floor, event_count, canonical_event_count, torn_line_count,
			branch_count, unanchored_load_count, decision_count, canonical_decision_count, decision_segment_count,
			torn_decision_line_count, snapshot_file_count, combat_file_count, mods_json, players_json, modifiers_json, header_json,
			taken_over_from_game_start_time, taken_over_at_floor)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Sv::Int(st),
            Sv::from(dir),
            Sv::from(header_ok),
            Sv::from(header.format_version),
            Sv::from(header.decisions_format_version),
            Sv::from(&header.spirelens_run_id),
            Sv::from(&header.created_at_utc),
            Sv::from(&header.updated_at_utc),
            Sv::from(header.recording_started_mid_run),
            game_version,
            game_commit,
            release_date,
            asm_hash,
            model_hash,
            Sv::from(&header.spirelens_version),
            Sv::from(&header.spirelens_core_build),
            Sv::from(&header.net_type),
            Sv::from(&header.seed_string),
            null_string(&header.seed_hash),
            character,
            Sv::from(players.len()),
            Sv::from(header.ascension),
            Sv::from(&header.game_mode),
            Sv::from(&header.daily_time_utc),
            Sv::from(&header.outcome),
            Sv::from(&header.ended_at_utc),
            Sv::from(header.final_floor),
            Sv::from(canonical_outcome),
            Sv::from(death_undone),
            Sv::from(max_floor),
            Sv::from(log.len()),
            Sv::from(timeline.canonical.len()),
            Sv::Int(torn),
            Sv::from(timeline.branches.len()),
            Sv::from(timeline.unanchored_loads.len()),
            Sv::Int(decision_count),
            Sv::Int(canonical_decisions),
            Sv::from(segments.len()),
            Sv::Int(torn_decisions),
            Sv::Int(count_files("snapshots")),
            Sv::Int(count_files("combats")),
            raw_json(&header.mods),
            raw_json(&header.players_raw),
            raw_json(&header.modifiers),
            header_json,
            taken_from,
            taken_floor,
        ],
    )?;

    put_source(
        &tx,
        &ing.now,
        dir,
        "recording",
        size,
        mtime,
        fingerprint,
        Some(st),
        "ok",
        "",
    )?;
    tx.commit()?;
    Ok(())
}

/// gzip.NewReader: the first member's header checked as Go checks it (its error text), then
/// every member read as one stream, as Go's multistream reader does.
fn open_gzip(mut f: fs::File) -> std::result::Result<Box<dyn Read>, String> {
    let mut head = [0u8; 10];
    let mut n = 0;
    while n < head.len() {
        match f.read(&mut head[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) => return Err(super::os_text(&e)),
        }
    }
    if n == 0 {
        return Err("EOF".to_string());
    }
    if n < head.len() {
        return Err("unexpected EOF".to_string());
    }
    if head[0] != 0x1f || head[1] != 0x8b || head[2] != 8 {
        return Err("gzip: invalid header".to_string());
    }
    let prefix = std::io::Cursor::new(head.to_vec());
    Ok(Box::new(flate2::read::MultiGzDecoder::new(prefix.chain(f))))
}
