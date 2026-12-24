//! The pure, game-independent parts of the SpireLens run-recording format
//! (docs/run-recording.md), as the importer reads them:
//!
//! - the events.jsonl envelope parse (ReplayFormat.TryParseEnvelope),
//! - the save-point key (ReplayFormat.BuildSavePointKey),
//! - the canonical-timeline cut (ReplayFormat.BuildCanonicalTimeline),
//! - the decision-segment file naming (DecisionFormat.ParseSegmentAnchor),
//! - the decision-record branch cut (DecisionFormat.CanonicalRecords).
//!
//! Core/Replay/ReplayFormat.cs and Core/Replay/DecisionFormat.cs are the source of truth; the
//! tests here mirror Tests/SpireLens.Core.Tests/RunRecordingFormatTests.cs and
//! DecisionRecordFormatTests.cs case for case.

use std::collections::{BTreeMap, HashSet};

use crate::gojson::{self, Kind, Val};

pub const EV_SAVE_POINT: &str = "save_point";
pub const EV_LOAD: &str = "load";
pub const EV_REWIND: &str = "rewind";
pub const EV_COMBAT_REPLAY_FILE: &str = "combat_replay_file";
pub const EV_RUN_END: &str = "run_end";
#[cfg(test)]
const EV_RUN_STARTED: &str = "run_started";
const EV_ACTION: &str = "action";
const EV_ACTION_RESULT: &str = "action_result";
#[cfg(test)]
const EV_CHOICE: &str = "choice";

/// ReplayLogEntry: the envelope fields the timeline cut needs, plus the payload fields the
/// importer reads off the same line (they take no part in the cut).
#[derive(Clone, Debug, Default)]
pub struct LogEntry {
    pub seq: i64,
    pub typ: String,
    /// data.key, when a string.
    pub key: Option<String>,
    /// data.snapshot, when a string.
    pub snapshot: Option<String>,
    /// data.dseq, the linked decision record.
    pub dseq: Option<i64>,
    /// data.to_seq and data.drop_seqs of a rewind.
    pub rewind: Option<(i64, Vec<i64>)>,
    /// data.action_id, which ties an input to its result.
    pub action_id: Option<i64>,
    /// Envelope "t".
    pub t: String,
    /// Envelope "floor".
    pub floor: Option<i64>,
    /// Envelope "act".
    pub act: Option<i64>,
    /// Envelope "in_combat".
    pub in_combat: Option<bool>,
    /// The raw data object (None when absent or not an object).
    pub data: Option<Vec<u8>>,
}

/// A JSON object's members as Go's map[string]json.RawMessage holds them: each key's last
/// value.
fn members(v: &Val) -> Option<BTreeMap<&str, &Val>> {
    let Kind::Obj(m) = &v.kind else { return None };
    let mut out = BTreeMap::new();
    for (k, val) in m {
        out.insert(k.as_str(), val);
    }
    Some(out)
}

/// JsonElement.TryGetInt64: a number token written as a plain integer that fits in 64 bits.
fn raw_int64(v: Option<&&Val>, src: &[u8]) -> Option<i64> {
    let v = v?;
    let s = std::str::from_utf8(v.raw(src)).ok()?;
    let first = *s.as_bytes().first()?;
    if !(first == b'-' || first.is_ascii_digit()) {
        return None;
    }
    gojson::go_parse_int(s)
}

fn raw_string(v: Option<&&Val>) -> Option<String> {
    match &v?.kind {
        Kind::Str(s) => Some(s.clone()),
        _ => None,
    }
}

/// Go's Unmarshal into a bool: true and false, and null leaving it false.
fn raw_bool(v: Option<&&Val>) -> Option<bool> {
    match &v?.kind {
        Kind::Bool(b) => Some(*b),
        Kind::Null => Some(false),
        _ => None,
    }
}

/// Parses one events.jsonl line the way ReplayFormat.TryParseEnvelope does. None for blank,
/// torn or non-JSON lines, a non-object root, a missing or non-integer seq, or a missing or
/// non-string type: a crash can leave a partial last line and readers skip it.
pub fn parse_envelope(line: &[u8]) -> Option<LogEntry> {
    let trimmed = crate::rundb::trim_space(line);
    if trimmed.is_empty() {
        return None;
    }
    let root_val = gojson::parse(trimmed).ok()?;
    let root = members(&root_val)?;
    let seq = raw_int64(root.get("seq"), trimmed)?;
    let typ = raw_string(root.get("type"))?;
    let mut entry = LogEntry {
        seq,
        typ,
        ..Default::default()
    };
    if let Some(t) = raw_string(root.get("t")) {
        entry.t = t;
    }
    entry.floor = raw_int64(root.get("floor"), trimmed);
    entry.act = raw_int64(root.get("act"), trimmed);
    entry.in_combat = raw_bool(root.get("in_combat"));
    if let Some(raw) = root.get("data")
        && let Some(data) = members(raw)
    {
        entry.data = Some(raw.raw(trimmed).to_vec());
        entry.key = raw_string(data.get("key"));
        entry.snapshot = raw_string(data.get("snapshot"));
        entry.dseq = raw_int64(data.get("dseq"), trimmed);
        entry.action_id = raw_int64(data.get("action_id"), trimmed);
        if let Some(to_seq) = raw_int64(data.get("to_seq"), trimmed) {
            let drop = match data.get("drop_seqs").map(|v| &v.kind) {
                Some(Kind::Arr(items)) => items
                    .iter()
                    .filter_map(|v| raw_int64(Some(&v), trimmed))
                    .collect(),
                _ => Vec::new(),
            };
            entry.rewind = Some((to_seq, drop));
        }
    }
    Some(entry)
}

/// The position of one named RNG stream inside a save.
#[cfg(test)]
pub struct RngPosition {
    pub name: String,
    pub counter: i32,
    pub state0: u64,
}

/// ReplayFormat.BuildSavePointKey: the save's place in the run plus an FNV-1a 64 fingerprint
/// of every RNG stream's (name, counter, s0), sorted by name ordinally.
#[cfg(test)]
pub fn build_save_point_key(
    act_index: i32,
    coord: Option<(i32, i32)>,
    floor: i32,
    pre_finished_room_type: Option<&str>,
    rngs: &[RngPosition],
) -> String {
    let mut sorted: Vec<&RngPosition> = rngs.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    let mut hash: u64 = 14695981039346656037;
    for r in sorted {
        hash = fnv(hash, &r.name);
        hash = fnv(hash, &r.counter.to_string());
        hash = fnv(hash, &r.state0.to_string());
    }
    let coord = match coord {
        Some((c, r)) => format!("{c},{r}"),
        None => "none".to_string(),
    };
    let room = pre_finished_room_type.unwrap_or("-");
    format!("a{act_index}/c{coord}/f{floor}/p{room}/r{hash:016x}")
}

#[cfg(test)]
fn fnv(mut hash: u64, s: &str) -> u64 {
    for b in s.bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(1099511628211);
    }
    // Field separator so ("ab","c") and ("a","bc") differ.
    hash ^= 0xff;
    hash.wrapping_mul(1099511628211)
}

/// ReplayBranch: events cut by a load. `anchor_seq` is the save point the game went back to
/// (None for an unanchored load), `load_seq` the load that cut it, `abandoned_seqs` the cut
/// events in path order.
#[derive(Clone, Debug, PartialEq)]
pub struct Branch {
    pub anchor_seq: Option<i64>,
    pub load_seq: i64,
    pub abandoned_seqs: Vec<i64>,
}

/// ReplayTimeline.
pub struct Timeline {
    pub canonical: Vec<LogEntry>,
    pub branches: Vec<Branch>,
    pub unanchored_loads: Vec<i64>,
}

impl Timeline {
    /// The set of seqs on the canonical path.
    pub fn canonical_seqs(&self) -> HashSet<i64> {
        self.canonical.iter().map(|e| e.seq).collect()
    }
}

/// ReplayFormat.BuildCanonicalTimeline. The game only ever resumes from a save, so load(K)
/// means everything recorded after the most recent save_point(K) on the current path did not
/// happen in the surviving timeline: it is cut (kept as a Branch) and the path continues from
/// that save point. A load whose key never appeared on the path starts a new unanchored root.
/// The load itself always joins the path.
///
/// A rewind is an undo during a fight, with no save involved: it cuts everything after its
/// to_seq, plus the inputs in drop_seqs, queued before that point but not in effect by then.
/// The first recordings with undo also listed inputs that were in effect: a listed event that
/// is not an input, or whose result is in the log by to_seq, stays.
pub fn build_canonical_timeline(log: &[LogEntry]) -> Timeline {
    let mut ordered: Vec<&LogEntry> = log.iter().collect();
    ordered.sort_by_key(|e| e.seq);
    let mut path: Vec<&LogEntry> = Vec::with_capacity(ordered.len());
    let mut branches = Vec::new();
    let mut unanchored = Vec::new();
    for &entry in &ordered {
        if entry.typ == EV_LOAD {
            let mut anchor: Option<usize> = None;
            if let Some(key) = &entry.key {
                for i in (0..path.len()).rev() {
                    if path[i].typ == EV_SAVE_POINT && path[i].key.as_ref() == Some(key) {
                        anchor = Some(i);
                        break;
                    }
                }
            }
            match anchor {
                Some(a) => {
                    let cut_from = a + 1;
                    if cut_from < path.len() {
                        branches.push(Branch {
                            anchor_seq: Some(path[a].seq),
                            load_seq: entry.seq,
                            abandoned_seqs: path[cut_from..].iter().map(|e| e.seq).collect(),
                        });
                        path.truncate(cut_from);
                    }
                }
                None => {
                    unanchored.push(entry.seq);
                    if !path.is_empty() {
                        branches.push(Branch {
                            anchor_seq: None,
                            load_seq: entry.seq,
                            abandoned_seqs: path.iter().map(|e| e.seq).collect(),
                        });
                        path.clear();
                    }
                }
            }
        }
        if entry.typ == EV_REWIND
            && let Some((to_seq, drop)) = &entry.rewind
        {
            let (undone, kept): (Vec<&LogEntry>, Vec<&LogEntry>) = path
                .iter()
                .partition(|e| {
                    e.seq > *to_seq || drop.contains(&e.seq) && still_waiting(&ordered, e, *to_seq)
                });
            if !undone.is_empty() {
                branches.push(Branch {
                    anchor_seq: Some(*to_seq),
                    load_seq: entry.seq,
                    abandoned_seqs: undone.iter().map(|e| e.seq).collect(),
                });
                path = kept;
            }
        }
        path.push(entry);
    }
    Timeline {
        canonical: path.into_iter().cloned().collect(),
        branches,
        unanchored_loads: unanchored,
    }
}

/// DecisionFormat.CanonicalRecords: the records whose linked event is on the canonical path,
/// in input order.
#[cfg(test)]
pub fn canonical_records<T: Clone>(
    timeline: &Timeline,
    records: &[T],
    event_seq_of: impl Fn(&T) -> i64,
) -> Vec<T> {
    let canonical = timeline.canonical_seqs();
    records
        .iter()
        .filter(|r| canonical.contains(&event_seq_of(r)))
        .cloned()
        .collect()
}

/// DecisionFormat.SegmentFileName.
#[cfg(test)]
pub fn segment_file_name(anchor_save_seq: i64) -> String {
    format!("s{anchor_save_seq:06}.jsonl")
}

/// DecisionFormat.ParseSegmentAnchor: the anchor seq in a decision segment file name (plain
/// or gzipped, any part suffix), or -1.
pub fn parse_segment_anchor(file_name: &str) -> i64 {
    let b = file_name.as_bytes();
    if b.first() != Some(&b's') {
        return -1;
    }
    let mut end = 1;
    while end < b.len() && b[end].is_ascii_digit() {
        end += 1;
    }
    if end == 1 {
        return -1;
    }
    file_name[1..end].parse::<i64>().unwrap_or(-1)
}

/// Whether a listed input had yet to take effect at to_seq.
fn still_waiting(log: &[&LogEntry], input: &LogEntry, to_seq: i64) -> bool {
    let happened = |id: i64| {
        log.iter().any(|e| {
            e.typ == EV_ACTION_RESULT
                && e.action_id == Some(id)
                && e.seq > input.seq
                && e.seq <= to_seq
        })
    };
    input.typ == EV_ACTION && !input.action_id.is_some_and(happened)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(seq: i64, typ: &str, key: Option<&str>) -> LogEntry {
        LogEntry {
            seq,
            typ: typ.to_string(),
            key: key.map(str::to_string),
            ..Default::default()
        }
    }

    fn with_dseq(mut entry: LogEntry, dseq: i64) -> LogEntry {
        entry.dseq = Some(dseq);
        entry
    }

    fn seqs(t: &Timeline) -> Vec<i64> {
        t.canonical.iter().map(|e| e.seq).collect()
    }

    // FormatLine_WritesEnvelopeContextAndData_AndParsesBack.
    #[test]
    fn parse_envelope_reads_envelope_context_and_data() {
        let line = br#"{"seq":7,"t":"2026-10-12T01:02:03.456Z","type":"save_point","floor":3,"data":{"key":"a0/c1,2/f3/p-/r00","snapshot":"snapshots/0002.json.gz"}}"#;
        let entry = parse_envelope(line).expect("expected the line to parse");
        assert_eq!(entry.seq, 7);
        assert_eq!(entry.typ, EV_SAVE_POINT);
        assert_eq!(entry.key.as_deref(), Some("a0/c1,2/f3/p-/r00"));
        assert_eq!(entry.snapshot.as_deref(), Some("snapshots/0002.json.gz"));
        assert_eq!(entry.t, "2026-10-12T01:02:03.456Z");
        assert_eq!(entry.floor, Some(3));
    }

    // TryParseEnvelope_RejectsBlankTornAndIncompleteLines.
    #[test]
    fn parse_envelope_rejects_blank_torn_and_incomplete_lines() {
        for line in ["", r#"{"seq":3,"ty"#, "not json", r#"{"type":"action"}"#] {
            assert!(
                parse_envelope(line.as_bytes()).is_none(),
                "expected {line:?} to be rejected"
            );
        }
    }

    // SavePointKey_IgnoresRngOrder_ButSeesAnyCounterChange.
    #[test]
    fn save_point_key_ignores_rng_order_but_sees_any_counter_change() {
        let rng = |n: &str, c: i32, s: u64| RngPosition {
            name: n.to_string(),
            counter: c,
            state0: s,
        };
        let a = [rng("run.Shuffle", 4, 11), rng("run.UpFront", 9, 22)];
        let b = [rng("run.UpFront", 9, 22), rng("run.Shuffle", 4, 11)];
        let moved = [rng("run.Shuffle", 5, 11), rng("run.UpFront", 9, 22)];
        let ka = build_save_point_key(0, Some((3, 2)), 4, None, &a);
        assert_eq!(
            ka,
            build_save_point_key(0, Some((3, 2)), 4, None, &b),
            "key depends on RNG order"
        );
        assert_ne!(
            ka,
            build_save_point_key(0, Some((3, 2)), 4, None, &moved),
            "key ignores a counter change"
        );
        assert_ne!(
            ka,
            build_save_point_key(0, Some((3, 2)), 4, Some("Monster"), &a),
            "key ignores the pre-finished room"
        );
        assert!(
            ka.starts_with("a0/c3,2/f4/p-/r"),
            "unexpected key shape {ka}"
        );
        let k = build_save_point_key(1, None, 0, None, &a);
        assert!(
            k.starts_with("a1/cnone/f0/p-/r"),
            "unexpected coordless key {k}"
        );
    }

    // Timeline_LinearLogIsCanonicalAsIs.
    #[test]
    fn timeline_linear_log_is_canonical_as_is() {
        let log = [
            e(1, EV_RUN_STARTED, None),
            e(2, EV_SAVE_POINT, Some("K1")),
            e(3, EV_ACTION, None),
            e(4, EV_SAVE_POINT, Some("K2")),
            e(5, EV_RUN_END, None),
        ];
        let tl = build_canonical_timeline(&log);
        assert_eq!(seqs(&tl), [1, 2, 3, 4, 5]);
        assert!(tl.branches.is_empty() && tl.unanchored_loads.is_empty());
    }

    // Timeline_LoadCutsBackToMatchingSavePoint_AndKeepsTheBranch.
    #[test]
    fn timeline_load_cuts_back_to_matching_save_point_and_keeps_the_branch() {
        let log = [
            e(1, EV_SAVE_POINT, Some("K1")),
            e(2, EV_ACTION, None),
            e(3, EV_SAVE_POINT, Some("K2")),
            e(4, EV_ACTION, None),
            e(5, EV_RUN_END, None),
            e(6, EV_LOAD, Some("K2")),
            e(7, EV_SAVE_POINT, Some("K2")),
            e(8, EV_ACTION, None),
            e(9, EV_RUN_END, None),
        ];
        let tl = build_canonical_timeline(&log);
        assert_eq!(seqs(&tl), [1, 2, 3, 6, 7, 8, 9]);
        assert_eq!(
            tl.branches,
            [Branch {
                anchor_seq: Some(3),
                load_seq: 6,
                abandoned_seqs: vec![4, 5]
            }]
        );
    }

    // Timeline_RepeatedRestartsOfOneRoomEachCutToTheLatestSavePoint.
    #[test]
    fn timeline_repeated_restarts_of_one_room_each_cut_to_the_latest_save_point() {
        let log = [
            e(1, EV_SAVE_POINT, Some("K1")),
            e(2, EV_ACTION, None),
            e(3, EV_LOAD, Some("K1")),
            e(4, EV_SAVE_POINT, Some("K1")),
            e(5, EV_ACTION, None),
            e(6, EV_LOAD, Some("K1")),
            e(7, EV_SAVE_POINT, Some("K1")),
            e(8, EV_ACTION, None),
        ];
        let tl = build_canonical_timeline(&log);
        assert_eq!(seqs(&tl), [1, 3, 4, 6, 7, 8]);
        assert_eq!(tl.branches.len(), 2);
        assert_eq!(tl.branches[0].abandoned_seqs, [2]);
        assert_eq!(tl.branches[1].abandoned_seqs, [5]);
    }

    // Timeline_ContinueImmediatelyAfterSave_CutsNothing.
    #[test]
    fn timeline_continue_immediately_after_save_cuts_nothing() {
        let log = [
            e(1, EV_SAVE_POINT, Some("K1")),
            e(2, EV_LOAD, Some("K1")),
            e(3, EV_ACTION, None),
        ];
        let tl = build_canonical_timeline(&log);
        assert_eq!(seqs(&tl), [1, 2, 3]);
        assert!(tl.branches.is_empty());
    }

    // Timeline_UnknownLoadKeyStartsAnUnanchoredRoot.
    #[test]
    fn timeline_unknown_load_key_starts_an_unanchored_root() {
        let log = [
            e(1, EV_SAVE_POINT, Some("K1")),
            e(2, EV_ACTION, None),
            e(3, EV_LOAD, Some("UNSEEN")),
            e(4, EV_ACTION, None),
        ];
        let tl = build_canonical_timeline(&log);
        assert_eq!(seqs(&tl), [3, 4]);
        assert_eq!(tl.unanchored_loads, [3]);
        assert_eq!(
            tl.branches,
            [Branch {
                anchor_seq: None,
                load_seq: 3,
                abandoned_seqs: vec![1, 2]
            }]
        );
    }

    // Timeline_RewindCutsTheUndoneInput_AndKeepsWhatHadAlreadyHappened: input 3 was queued
    // while 2 was still playing, so 2's choice (4) comes after it and must survive.
    #[test]
    fn timeline_rewind_cuts_queued_inputs_and_everything_after() {
        let line = br#"{"seq":7,"type":"rewind","data":{"to_seq":4,"drop_seqs":[3]}}"#;
        let log = [
            e(1, EV_SAVE_POINT, Some("K1")),
            e(2, EV_ACTION, None),
            e(3, EV_ACTION, None),
            e(4, EV_CHOICE, None),
            e(5, "action_result", None),
            e(6, "checksum", None),
            parse_envelope(line).expect("rewind"),
            e(8, EV_ACTION, None),
        ];
        let tl = build_canonical_timeline(&log);
        assert_eq!(seqs(&tl), [1, 2, 4, 7, 8]);
        assert_eq!(tl.branches[0].abandoned_seqs, [3, 5, 6]);
    }

    // The first recordings with undo listed inputs that had long since happened.
    #[test]
    fn timeline_rewind_leaves_listed_inputs_that_had_happened() {
        let line = |s: &str| parse_envelope(s.as_bytes()).expect("envelope");
        let log = [
            e(1, EV_SAVE_POINT, Some("K1")),
            line(r#"{"seq":2,"type":"action","data":{"action_id":7}}"#),
            line(r#"{"seq":3,"type":"action_result","data":{"action_id":7}}"#),
            e(4, "checksum", None),
            line(r#"{"seq":5,"type":"action","data":{"action_id":8}}"#),
            line(r#"{"seq":6,"type":"action_result","data":{"action_id":8}}"#),
            line(r#"{"seq":7,"type":"rewind","data":{"to_seq":5,"drop_seqs":[2,4,5]}}"#),
        ];
        let tl = build_canonical_timeline(&log);
        assert_eq!(seqs(&tl), [1, 2, 3, 4, 7]);
        assert_eq!(tl.branches[0].abandoned_seqs, [5, 6]);
    }

    // The C# cut orders by seq first; a log read out of order must give the same answer.
    #[test]
    fn timeline_orders_by_seq_before_cutting() {
        let log = [
            e(3, EV_LOAD, Some("K1")),
            e(1, EV_SAVE_POINT, Some("K1")),
            e(2, EV_ACTION, None),
        ];
        assert_eq!(seqs(&build_canonical_timeline(&log)), [1, 3]);
    }

    // SegmentNames_RoundTripTheirAnchor.
    #[test]
    fn segment_names_round_trip_their_anchor() {
        assert_eq!(segment_file_name(301), "s000301.jsonl");
        for (name, want) in [
            ("s000301.jsonl", 301),
            ("s000301.jsonl.gz", 301),
            ("s000301.1.jsonl.gz", 301),
            ("header.json", -1),
            ("s.jsonl", -1),
            ("", -1),
        ] {
            assert_eq!(parse_segment_anchor(name), want, "{name}");
        }
    }

    // EventEnvelope_ExposesTheLinkedDecisionSeq.
    #[test]
    fn event_envelope_exposes_the_linked_decision_seq() {
        let entry = parse_envelope(
            br#"{"seq":9,"t":"2026-10-12T00:00:00.000Z","type":"action","data":{"dseq":4}}"#,
        )
        .unwrap();
        assert_eq!(entry.dseq, Some(4));
    }

    // CanonicalRecords_FollowTheEventBranchCut.
    #[test]
    fn canonical_records_follow_the_event_branch_cut() {
        let log = [
            e(1, EV_SAVE_POINT, Some("K1")),
            e(2, EV_SAVE_POINT, Some("K2")),
            with_dseq(e(3, EV_ACTION, None), 1),
            with_dseq(e(4, EV_CHOICE, None), 2),
            e(5, EV_RUN_END, None),
            e(6, EV_LOAD, Some("K2")),
            e(7, EV_SAVE_POINT, Some("K2")),
            with_dseq(e(8, EV_ACTION, None), 3),
        ];
        let records = [(1i64, 3i64), (2, 4), (3, 8)];
        let kept = canonical_records(&build_canonical_timeline(&log), &records, |r| r.1);
        assert_eq!(kept, [(3, 8)]);
    }
}
