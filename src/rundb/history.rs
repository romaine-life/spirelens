//! The game's run history files (MegaCrit.Sts2.Core.Runs.RunHistory), written to
//! saves/history/{start_time}.run at run end. Only the fields the tables use are typed; the
//! whole file is kept in history_runs.raw_json.

use std::collections::{BTreeMap, HashMap};

use rusqlite::Connection;

use super::ingest::{
    Ingester, SourceReport, exec, load_sources, marshal_strings, put_source, read_file_stable,
    sha256_hex,
};
use super::{Error, Result, Sv, null_string, raw_json};
use crate::gojson::{self, Dec, Kind, Val, W};
use crate::gopath;

// Go's type names, which its decode errors quote.
const T_CARD: &str = "rundb.historyCard";
const T_ENCH: &str =
    "struct { ID string \"json:\\\"id\\\"\"; Amount *int64 \"json:\\\"amount\\\"\" }";
const T_RELIC: &str = "struct { ID string \"json:\\\"id\\\"\"; FloorAddedToDeck *int64 \"json:\\\"floor_added_to_deck\\\"\" }";
const T_CARD_CHOICE: &str = "struct { Card rundb.historyCard \"json:\\\"card\\\"\"; WasPicked bool \"json:\\\"was_picked\\\"\" }";
const T_ANCIENT: &str = "struct { TextKey string \"json:\\\"TextKey\\\"\"; WasChosen bool \"json:\\\"was_chosen\\\"\" }";
const T_TITLE: &str = "struct { Key string \"json:\\\"key\\\"\" }";
const T_EVENT_CHOICE: &str =
    "struct { Title struct { Key string \"json:\\\"key\\\"\" } \"json:\\\"title\\\"\" }";
const T_TRANSFORMED: &str = "struct { OriginalCard rundb.historyCard \"json:\\\"original_card\\\"\"; FinalCard rundb.historyCard \"json:\\\"final_card\\\"\" }";
const T_ENCHANTED: &str = "struct { Card rundb.historyCard \"json:\\\"card\\\"\"; Enchantment string \"json:\\\"enchantment\\\"\" }";
const T_HEAD: &str = "struct { StartTime *int64 \"json:\\\"start_time\\\"\" }";

fn slice_ty(elem: &str) -> String {
    format!("[]{elem}")
}

#[derive(Default)]
struct Enchantment {
    id: String,
    amount: Option<i64>,
}

#[derive(Default)]
struct HistoryCard {
    id: String,
    current_upgrade_level: Option<i64>,
    enchantment: Option<Enchantment>,
    floor_added_to_deck: Option<i64>,
}

impl HistoryCard {
    fn enchantment_id(&self) -> Sv {
        match &self.enchantment {
            None => Sv::Null,
            Some(e) => null_string(&e.id),
        }
    }
}

fn dec_card(d: &mut Dec, v: &Val, c: &mut HistoryCard) {
    d.object(
        v,
        "historyCard",
        T_CARD,
        &[
            "id",
            "current_upgrade_level",
            "enchantment",
            "floor_added_to_deck",
        ],
        |d, f, v| match f {
            "id" => d.string(v, &mut c.id),
            "current_upgrade_level" => d.opt_i64(v, &mut c.current_upgrade_level),
            "enchantment" => {
                if !Dec::allocates(v) {
                    c.enchantment = None;
                    return;
                }
                let e = c.enchantment.get_or_insert_with(Enchantment::default);
                d.object(v, "", T_ENCH, &["id", "amount"], |d, f, v| match f {
                    "id" => d.string(v, &mut e.id),
                    _ => d.opt_i64(v, &mut e.amount),
                });
            }
            _ => d.opt_i64(v, &mut c.floor_added_to_deck),
        },
    );
}

#[derive(Default)]
struct Relic {
    id: String,
    floor_added_to_deck: Option<i64>,
}

#[derive(Default)]
struct HistoryPlayer {
    id: Option<i64>,
    character: String,
    deck: Option<Vec<HistoryCard>>,
    relics: Option<Vec<Relic>>,
    potions: Vec<u8>,
    badges: Vec<u8>,
    max_potion_slot_count: Option<i64>,
}

#[derive(Default)]
struct HistoryRoom {
    room_type: String,
    model_id: Option<String>,
    monster_ids: Vec<u8>,
    turns_taken: Option<i64>,
}

#[derive(Default)]
struct HistoryMapPoint {
    map_point_type: String,
    rooms: Option<Vec<HistoryRoom>>,
    /// Each entry's value, for its own decode and its raw text.
    player_stats: Option<Vec<Val>>,
}

#[derive(Default)]
struct HistoryRun {
    schema_version: Option<i64>,
    platform_type: String,
    game_mode: String,
    win: Option<bool>,
    seed: String,
    start_time: Option<i64>,
    run_time: String,
    ascension: Option<i64>,
    build_id: String,
    was_abandoned: Option<bool>,
    killed_by_encounter: String,
    killed_by_event: String,
    players: Option<Vec<HistoryPlayer>>,
    acts: Vec<u8>,
    modifiers: Vec<u8>,
    map_point_history: Option<Vec<Option<Vec<HistoryMapPoint>>>>,
}

fn dec_history_run(d: &mut Dec, v: &Val, run: &mut HistoryRun) {
    const FIELDS: &[&str] = &[
        "schema_version",
        "platform_type",
        "game_mode",
        "win",
        "seed",
        "start_time",
        "run_time",
        "ascension",
        "build_id",
        "was_abandoned",
        "killed_by_encounter",
        "killed_by_event",
        "players",
        "acts",
        "modifiers",
        "map_point_history",
    ];
    d.object(
        v,
        "historyRun",
        "rundb.historyRun",
        FIELDS,
        |d, f, v| match f {
            "schema_version" => d.opt_i64(v, &mut run.schema_version),
            "platform_type" => d.string(v, &mut run.platform_type),
            "game_mode" => d.string(v, &mut run.game_mode),
            "win" => d.opt_bool(v, &mut run.win),
            "seed" => d.string(v, &mut run.seed),
            "start_time" => d.opt_i64(v, &mut run.start_time),
            "run_time" => d.number(v, &mut run.run_time),
            "ascension" => d.opt_i64(v, &mut run.ascension),
            "build_id" => d.string(v, &mut run.build_id),
            "was_abandoned" => d.opt_bool(v, &mut run.was_abandoned),
            "killed_by_encounter" => d.string(v, &mut run.killed_by_encounter),
            "killed_by_event" => d.string(v, &mut run.killed_by_event),
            "players" => d.slice(
                v,
                &mut run.players,
                "[]rundb.historyPlayer",
                |d, v, p: &mut HistoryPlayer| dec_player(d, v, p),
            ),
            "acts" => run.acts = d.raw(v),
            "modifiers" => run.modifiers = d.raw(v),
            _ => d.slice(
                v,
                &mut run.map_point_history,
                "[][]rundb.historyMapPoint",
                |d, v, act: &mut Option<Vec<HistoryMapPoint>>| {
                    d.slice(
                        v,
                        act,
                        "[]rundb.historyMapPoint",
                        |d, v, mp: &mut HistoryMapPoint| dec_map_point(d, v, mp),
                    )
                },
            ),
        },
    );
}

fn dec_player(d: &mut Dec, v: &Val, p: &mut HistoryPlayer) {
    const FIELDS: &[&str] = &[
        "id",
        "character",
        "deck",
        "relics",
        "potions",
        "badges",
        "max_potion_slot_count",
    ];
    d.object(
        v,
        "historyPlayer",
        "rundb.historyPlayer",
        FIELDS,
        |d, f, v| match f {
            "id" => d.opt_i64(v, &mut p.id),
            "character" => d.string(v, &mut p.character),
            "deck" => d.slice(
                v,
                &mut p.deck,
                &slice_ty(T_CARD),
                |d, v, c: &mut HistoryCard| dec_card(d, v, c),
            ),
            "relics" => d.slice(
                v,
                &mut p.relics,
                &slice_ty(T_RELIC),
                |d, v, r: &mut Relic| {
                    d.object(
                        v,
                        "",
                        T_RELIC,
                        &["id", "floor_added_to_deck"],
                        |d, f, v| match f {
                            "id" => d.string(v, &mut r.id),
                            _ => d.opt_i64(v, &mut r.floor_added_to_deck),
                        },
                    )
                },
            ),
            "potions" => p.potions = d.raw(v),
            "badges" => p.badges = d.raw(v),
            _ => d.opt_i64(v, &mut p.max_potion_slot_count),
        },
    );
}

fn dec_map_point(d: &mut Dec, v: &Val, mp: &mut HistoryMapPoint) {
    d.object(
        v,
        "historyMapPoint",
        "rundb.historyMapPoint",
        &["map_point_type", "rooms", "player_stats"],
        |d, f, v| match f {
            "map_point_type" => d.string(v, &mut mp.map_point_type),
            "rooms" => d.slice(
                v,
                &mut mp.rooms,
                "[]rundb.historyRoom",
                |d, v, r: &mut HistoryRoom| {
                    d.object(
                        v,
                        "historyRoom",
                        "rundb.historyRoom",
                        &["room_type", "model_id", "monster_ids", "turns_taken"],
                        |d, f, v| match f {
                            "room_type" => d.string(v, &mut r.room_type),
                            "model_id" => d.opt_string(v, &mut r.model_id),
                            "monster_ids" => r.monster_ids = d.raw(v),
                            _ => d.opt_i64(v, &mut r.turns_taken),
                        },
                    )
                },
            ),
            _ => d.slice(
                v,
                &mut mp.player_stats,
                "[]json.RawMessage",
                |_, v, slot: &mut Val| *slot = v.clone(),
            ),
        },
    );
}

#[derive(Default)]
struct HistoryChoice {
    choice: String,
    was_picked: bool,
}

#[derive(Default)]
struct CardChoice {
    card: HistoryCard,
    was_picked: bool,
}

#[derive(Default)]
struct AncientChoice {
    text_key: String,
    was_chosen: bool,
}

#[derive(Default)]
struct Transformed {
    original_card: HistoryCard,
    final_card: HistoryCard,
}

#[derive(Default)]
struct Enchanted {
    card: HistoryCard,
    enchantment: String,
}

#[derive(Default)]
struct PlayerStats {
    player_id: Option<i64>,
    current_gold: Option<i64>,
    current_hp: Option<i64>,
    max_hp: Option<i64>,
    damage_taken: Option<i64>,
    hp_healed: Option<i64>,
    max_hp_gained: Option<i64>,
    max_hp_lost: Option<i64>,
    gold_gained: Option<i64>,
    gold_spent: Option<i64>,
    gold_lost: Option<i64>,
    gold_stolen: Option<i64>,
    card_choices: Option<Vec<CardChoice>>,
    relic_choices: Option<Vec<HistoryChoice>>,
    potion_choices: Option<Vec<HistoryChoice>>,
    ancient_choice: Option<Vec<AncientChoice>>,
    event_choices: Option<Vec<String>>,
    cards_gained: Option<Vec<HistoryCard>>,
    cards_removed: Option<Vec<HistoryCard>>,
    cards_transformed: Option<Vec<Transformed>>,
    cards_enchanted: Option<Vec<Enchanted>>,
    lists: BTreeMap<&'static str, Option<Vec<String>>>,
}

const STRING_LISTS: &[&str] = &[
    "upgraded_cards",
    "downgraded_cards",
    "bought_relics",
    "bought_potions",
    "bought_colorless",
    "potion_used",
    "potion_discarded",
    "relics_removed",
    "rest_site_choices",
    "completed_quests",
];

impl PlayerStats {
    fn list(&self, name: &str) -> &[String] {
        self.lists
            .get(name)
            .and_then(|l| l.as_deref())
            .unwrap_or(&[])
    }
}

fn dec_choice(d: &mut Dec, v: &Val, c: &mut HistoryChoice) {
    d.object(
        v,
        "historyChoice",
        "rundb.historyChoice",
        &["choice", "was_picked"],
        |d, f, v| match f {
            "choice" => d.string(v, &mut c.choice),
            _ => d.boolean(v, &mut c.was_picked),
        },
    );
}

fn dec_stats(d: &mut Dec, v: &Val, ps: &mut PlayerStats) {
    let mut fields: Vec<&'static str> = vec![
        "player_id",
        "current_gold",
        "current_hp",
        "max_hp",
        "damage_taken",
        "hp_healed",
        "max_hp_gained",
        "max_hp_lost",
        "gold_gained",
        "gold_spent",
        "gold_lost",
        "gold_stolen",
        "card_choices",
        "relic_choices",
        "potion_choices",
        "ancient_choice",
        "event_choices",
        "cards_gained",
        "cards_removed",
        "cards_transformed",
        "cards_enchanted",
    ];
    fields.extend_from_slice(STRING_LISTS);
    d.object(
        v,
        "historyPlayerStats",
        "rundb.historyPlayerStats",
        &fields,
        |d, f, v| match f {
            "player_id" => d.opt_i64(v, &mut ps.player_id),
            "current_gold" => d.opt_i64(v, &mut ps.current_gold),
            "current_hp" => d.opt_i64(v, &mut ps.current_hp),
            "max_hp" => d.opt_i64(v, &mut ps.max_hp),
            "damage_taken" => d.opt_i64(v, &mut ps.damage_taken),
            "hp_healed" => d.opt_i64(v, &mut ps.hp_healed),
            "max_hp_gained" => d.opt_i64(v, &mut ps.max_hp_gained),
            "max_hp_lost" => d.opt_i64(v, &mut ps.max_hp_lost),
            "gold_gained" => d.opt_i64(v, &mut ps.gold_gained),
            "gold_spent" => d.opt_i64(v, &mut ps.gold_spent),
            "gold_lost" => d.opt_i64(v, &mut ps.gold_lost),
            "gold_stolen" => d.opt_i64(v, &mut ps.gold_stolen),
            "card_choices" => d.slice(
                v,
                &mut ps.card_choices,
                &slice_ty(T_CARD_CHOICE),
                |d, v, c: &mut CardChoice| {
                    d.object(
                        v,
                        "",
                        T_CARD_CHOICE,
                        &["card", "was_picked"],
                        |d, f, v| match f {
                            "card" => dec_card(d, v, &mut c.card),
                            _ => d.boolean(v, &mut c.was_picked),
                        },
                    )
                },
            ),
            "relic_choices" => d.slice(
                v,
                &mut ps.relic_choices,
                "[]rundb.historyChoice",
                dec_choice,
            ),
            "potion_choices" => d.slice(
                v,
                &mut ps.potion_choices,
                "[]rundb.historyChoice",
                dec_choice,
            ),
            "ancient_choice" => d.slice(
                v,
                &mut ps.ancient_choice,
                &slice_ty(T_ANCIENT),
                |d, v, a: &mut AncientChoice| {
                    d.object(
                        v,
                        "",
                        T_ANCIENT,
                        &["TextKey", "was_chosen"],
                        |d, f, v| match f {
                            "TextKey" => d.string(v, &mut a.text_key),
                            _ => d.boolean(v, &mut a.was_chosen),
                        },
                    )
                },
            ),
            "event_choices" => d.slice(
                v,
                &mut ps.event_choices,
                &slice_ty(T_EVENT_CHOICE),
                |d, v, key: &mut String| {
                    d.object(v, "", T_EVENT_CHOICE, &["title"], |d, _, v| {
                        d.object(v, "", T_TITLE, &["key"], |d, _, v| d.string(v, key))
                    })
                },
            ),
            "cards_gained" => d.slice(v, &mut ps.cards_gained, &slice_ty(T_CARD), dec_card),
            "cards_removed" => d.slice(v, &mut ps.cards_removed, &slice_ty(T_CARD), dec_card),
            "cards_transformed" => d.slice(
                v,
                &mut ps.cards_transformed,
                &slice_ty(T_TRANSFORMED),
                |d, v, t: &mut Transformed| {
                    d.object(
                        v,
                        "",
                        T_TRANSFORMED,
                        &["original_card", "final_card"],
                        |d, f, v| match f {
                            "original_card" => dec_card(d, v, &mut t.original_card),
                            _ => dec_card(d, v, &mut t.final_card),
                        },
                    )
                },
            ),
            "cards_enchanted" => d.slice(
                v,
                &mut ps.cards_enchanted,
                &slice_ty(T_ENCHANTED),
                |d, v, e: &mut Enchanted| {
                    d.object(
                        v,
                        "",
                        T_ENCHANTED,
                        &["card", "enchantment"],
                        |d, f, v| match f {
                            "card" => dec_card(d, v, &mut e.card),
                            _ => d.string(v, &mut e.enchantment),
                        },
                    )
                },
            ),
            list => {
                let slot = ps.lists.entry(list).or_default();
                d.slice(v, slot, "[]string", |d, v, s: &mut String| d.string(v, s));
            }
        },
    );
}

struct HistoryFile {
    path: String,
    is_backup: bool,
    size: i64,
    mtime_ns: i64,
    sha: String,
    start_time: i64,
    /// None when unchanged and not read.
    content: Option<Vec<u8>>,
    changed: bool,
}

/// isHistoryName accepts "<digits>.run" and "<digits>.run.backup".
fn is_history_name(name: &str) -> Option<bool> {
    let (base, backup) = if let Some(b) = name.strip_suffix(".run.backup") {
        (b, true)
    } else {
        let b = name.strip_suffix(".run")?;
        (b, false)
    };
    gojson::go_parse_int(base)?;
    Some(backup)
}

/// The `start_time` Go read first, with its error text.
fn head_start_time(content: &[u8]) -> std::result::Result<Option<i64>, String> {
    let v = gojson::parse(content)?;
    let mut d = Dec::new(content);
    let mut st = None;
    d.object(&v, "", T_HEAD, &["start_time"], |d, _, v| {
        d.opt_i64(v, &mut st)
    });
    d.finish()?;
    Ok(st)
}

pub fn ingest_history(ing: &mut Ingester, dirs: &[String], rep: &mut SourceReport) -> Result<()> {
    let prior = load_sources(ing.db, "history")?;
    let mut files: Vec<HistoryFile> = Vec::new();
    let mut seen_dir: HashMap<String, bool> = HashMap::new();
    for dir in dirs {
        let abs = std::path::absolute(gopath::os_path(dir))
            .map(|p| gopath::clean(&p.to_string_lossy()))
            .unwrap_or_default();
        let key = abs.to_lowercase();
        if seen_dir.contains_key(&key) {
            continue;
        }
        seen_dir.insert(key, true);
        let entries = match super::read_dir(dir) {
            Ok(e) => e,
            Err(e) => {
                ing.warnf(format!(
                    "history: cannot list {dir}: {}",
                    super::read_dir_err(dir, &e)
                ));
                continue;
            }
        };
        for ent in entries {
            if ent.is_dir {
                continue;
            }
            let Some(backup) = is_history_name(&ent.name) else {
                rep.note("ignored_non_run_files", 1);
                continue;
            };
            rep.seen += 1;
            let path = gopath::join2(dir, &ent.name);
            let meta = match ent.entry.metadata() {
                Ok(m) => m,
                Err(e) => {
                    ing.warnf(format!(
                        "history: cannot stat {path}: {}",
                        super::path_err("stat", &path, &e)
                    ));
                    rep.failed += 1;
                    continue;
                }
            };
            let (size, mtime) = super::ingest::size_mtime(&meta);
            let mut hf = HistoryFile {
                path: path.clone(),
                is_backup: backup,
                size,
                mtime_ns: mtime,
                sha: String::new(),
                start_time: 0,
                content: None,
                changed: false,
            };
            if let Some(p) = prior.get(&path)
                && !ing.opts.force
                && p.unchanged(size, mtime)
            {
                if p.status == "error" || p.start_time.is_none() {
                    rep.note("still_failing_unchanged", 1);
                    continue;
                }
                hf.sha = p.fingerprint.clone();
                hf.start_time = p.start_time.unwrap();
                files.push(hf);
                continue;
            }
            let (content, size2, mtime2) = match read_file_stable(&path) {
                Ok(r) => r,
                Err(e) => {
                    ing.warnf(format!("history: cannot read {path}: {e}"));
                    rep.failed += 1;
                    continue;
                }
            };
            hf.size = size2;
            hf.mtime_ns = mtime2;
            hf.sha = sha256_hex(&content);
            hf.changed = true;
            let head = head_start_time(&content);
            let st = match head {
                Ok(Some(st)) => st,
                other => {
                    let msg = match other {
                        Err(e) => e,
                        _ => "missing start_time".to_string(),
                    };
                    ing.warnf(format!("history: skipping malformed {path}: {msg}"));
                    rep.failed += 1;
                    put_source(
                        ing.db,
                        &ing.now,
                        &path,
                        "history",
                        hf.size,
                        hf.mtime_ns,
                        &hf.sha,
                        None,
                        "error",
                        &msg,
                    )?;
                    continue;
                }
            };
            hf.content = Some(content);
            hf.start_time = st;
            if !gopath::base(&path).starts_with(&format!("{st}.")) {
                rep.note("name_start_time_mismatch", 1);
                ing.warnf(format!(
                    "history: {path} has start_time {st} (name disagrees); keyed by start_time"
                ));
            }
            files.push(hf);
        }
    }

    // Dedupe: one run per start_time, across profiles and .backup copies.
    let mut groups: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (i, f) in files.iter().enumerate() {
        groups.entry(f.start_time).or_default().push(i);
    }

    let mut existing: HashMap<i64, String> = HashMap::new();
    for r in super::query_all(
        ing.db,
        "SELECT game_start_time, content_sha256 FROM history_runs",
        &[],
    )? {
        let st = super::ingest::int_col(&r[0], 0, "game_start_time")?;
        let sha = r[1].ns().ok_or_else(|| {
            super::scan_err(
                1,
                "content_sha256",
                "converting NULL to string is unsupported".into(),
            )
        })?;
        existing.insert(st, sha);
    }

    let unique = groups.len() as i64;
    for (&st, group) in groups.iter_mut() {
        group.sort_by(|&a, &b| {
            let (a, b) = (&files[a], &files[b]);
            if a.is_backup != b.is_backup {
                return a.is_backup.cmp(&b.is_backup); // a real .run beats its .backup
            }
            if a.mtime_ns != b.mtime_ns {
                return b.mtime_ns.cmp(&a.mtime_ns); // then the newest write
            }
            a.path.cmp(&b.path)
        });
        let chosen = group[0];
        if group.len() > 1 {
            rep.note("duplicate_copies", group.len() as i64 - 1);
            let shas: std::collections::HashSet<&str> =
                group.iter().map(|&i| files[i].sha.as_str()).collect();
            if shas.len() > 1 {
                rep.note("runs_with_differing_copies", 1);
                ing.warnf(format!(
                    "history: start_time {st} has {} copies with different content; using {}",
                    group.len(),
                    files[chosen].path
                ));
            }
        }
        if files[chosen].is_backup {
            rep.note("runs_only_in_backup", 1);
        }
        let any_changed = group.iter().any(|&i| files[i].changed);
        if let Some(sha) = existing.get(&st)
            && *sha == files[chosen].sha
            && !any_changed
            && !ing.opts.force
        {
            rep.unchanged += 1;
            continue;
        }

        if files[chosen].content.is_none() {
            let path = files[chosen].path.clone();
            match read_file_stable(&path) {
                Ok((content, size, mtime)) => {
                    let f = &mut files[chosen];
                    f.sha = sha256_hex(&content);
                    f.content = Some(content);
                    f.size = size;
                    f.mtime_ns = mtime;
                }
                Err(e) => {
                    ing.warnf(format!("history: cannot read {path}: {e}"));
                    rep.failed += 1;
                    continue;
                }
            }
        }
        let content = files[chosen].content.clone().unwrap();
        let mut run = HistoryRun::default();
        let parsed = gojson::parse(&content).and_then(|v| {
            let mut d = Dec::new(&content);
            dec_history_run(&mut d, &v, &mut run);
            d.finish().map(|_| v)
        });
        let root = match parsed {
            Ok(v) => v,
            Err(e) => {
                let f = &files[chosen];
                ing.warnf(format!("history: skipping malformed {}: {e}", f.path));
                rep.failed += 1;
                put_source(
                    ing.db,
                    &ing.now,
                    &f.path,
                    "history",
                    f.size,
                    f.mtime_ns,
                    &f.sha,
                    Some(st),
                    "error",
                    &e,
                )?;
                continue;
            }
        };
        let _ = root;

        let tx = ing.db.unchecked_transaction()?;
        let group_files: Vec<&HistoryFile> = group.iter().map(|&i| &files[i]).collect();
        write_history_run(&tx, st, &files[chosen], &group_files, &run, &content)
            .map_err(|e| Error(format!("{}: {e}", files[chosen].path)))?;
        for &i in group.iter() {
            let f = &files[i];
            let (status, msg) = if i != chosen {
                ("duplicate", format!("same run as {}", files[chosen].path))
            } else {
                ("ok", String::new())
            };
            put_source(
                &tx,
                &ing.now,
                &f.path,
                "history",
                f.size,
                f.mtime_ns,
                &f.sha,
                Some(st),
                status,
                &msg,
            )?;
        }
        tx.commit()?;
        rep.ingested += 1;
    }
    rep.note("unique_runs", unique);
    Ok(())
}

fn upgrade_level(v: Option<i64>) -> Sv {
    Sv::Int(v.unwrap_or(0))
}

/// noneToNull maps the game's ModelId.none ("NONE.NONE") and "" to NULL.
fn none_to_null(s: &str) -> Sv {
    if s.is_empty() || s == "NONE.NONE" {
        Sv::Null
    } else {
        Sv::from(s)
    }
}

/// Go's marshalJSON of a map point's rooms: each room's four typed fields.
fn marshal_rooms(rooms: &Option<Vec<HistoryRoom>>) -> Sv {
    let Some(rooms) = rooms else { return Sv::Null };
    if rooms.is_empty() {
        return Sv::Null;
    }
    let mut w = W::new(true);
    w.b.push(b'[');
    for (i, r) in rooms.iter().enumerate() {
        if i > 0 {
            w.b.push(b',');
        }
        let mut first = true;
        w.b.push(b'{');
        w.key(&mut first, "room_type");
        w.str(&r.room_type);
        w.key(&mut first, "model_id");
        w.opt_str(&r.model_id);
        w.key(&mut first, "monster_ids");
        if r.monster_ids.is_empty() {
            w.null();
        } else {
            w.raw(&r.monster_ids);
        }
        w.key(&mut first, "turns_taken");
        w.opt_i64(&r.turns_taken);
        w.b.push(b'}');
    }
    w.b.push(b']');
    Sv::Text(w.b)
}

fn write_history_run(
    tx: &Connection,
    st: i64,
    chosen: &HistoryFile,
    group: &[&HistoryFile],
    run: &HistoryRun,
    content: &[u8],
) -> Result<()> {
    for table in [
        "history_runs",
        "run_players",
        "run_floors",
        "run_choices",
        "run_floor_items",
        "run_deck",
        "run_relics",
    ] {
        exec(
            tx,
            &format!("DELETE FROM {table} WHERE game_start_time = ?"),
            &[Sv::Int(st)],
        )?;
    }
    let paths: Vec<String> = group.iter().map(|f| f.path.clone()).collect();
    let floors: usize = run
        .map_point_history
        .iter()
        .flatten()
        .map(|act| act.as_ref().map_or(0, Vec::len))
        .sum();
    let players: &[HistoryPlayer] = run.players.as_deref().unwrap_or(&[]);
    let character = players.first().map(|p| p.character.as_str()).unwrap_or("");
    let run_time = if run.run_time.is_empty() {
        Sv::Null
    } else {
        match super::go_parse_float(&run.run_time) {
            Some(f) => Sv::Int(f as i64),
            None => Sv::Null,
        }
    };
    exec(
        tx,
        "
		INSERT INTO history_runs (game_start_time, source_path, copies, copy_paths, content_sha256,
			schema_version, build_id, platform_type, game_mode, seed, ascension, win, was_abandoned,
			killed_by_encounter, killed_by_event, run_time_seconds, player_count, character,
			floor_reached, acts_json, modifiers_json, raw_json)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Sv::Int(st),
            Sv::from(chosen.path.as_str()),
            Sv::from(group.len()),
            marshal_strings(&Some(paths)),
            Sv::from(chosen.sha.as_str()),
            Sv::from(run.schema_version),
            null_string(&run.build_id),
            null_string(&run.platform_type),
            null_string(&run.game_mode),
            null_string(&run.seed),
            Sv::from(run.ascension),
            Sv::from(run.win),
            Sv::from(run.was_abandoned),
            none_to_null(&run.killed_by_encounter),
            none_to_null(&run.killed_by_event),
            run_time,
            Sv::from(players.len()),
            null_string(character),
            Sv::from(floors),
            raw_json(&run.acts),
            raw_json(&run.modifiers),
            Sv::Text(content.to_vec()),
        ],
    )?;

    for (i, p) in players.iter().enumerate() {
        let pid = p.id.unwrap_or(i as i64 + 1);
        exec(
            tx,
            "
			INSERT OR REPLACE INTO run_players (game_start_time, player_id, ordinal, character, max_potion_slot_count, badges_json, potions_json)
			VALUES (?, ?, ?, ?, ?, ?, ?)",
            &[
                Sv::Int(st),
                Sv::Int(pid),
                Sv::from(i),
                null_string(&p.character),
                Sv::from(p.max_potion_slot_count),
                raw_json(&p.badges),
                raw_json(&p.potions),
            ],
        )?;
        for (j, c) in p.deck.iter().flatten().enumerate() {
            let amount = c
                .enchantment
                .as_ref()
                .map_or(Sv::Null, |e| Sv::from(e.amount));
            exec(
                tx,
                "
				INSERT OR REPLACE INTO run_deck (game_start_time, player_id, ordinal, card_id, upgrade_level, enchantment_id, enchantment_amount, floor_added)
				VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                &[
                    Sv::Int(st),
                    Sv::Int(pid),
                    Sv::from(j),
                    Sv::from(c.id.as_str()),
                    upgrade_level(c.current_upgrade_level),
                    c.enchantment_id(),
                    amount,
                    Sv::from(c.floor_added_to_deck),
                ],
            )?;
        }
        for (j, r) in p.relics.iter().flatten().enumerate() {
            exec(
                tx,
                "
				INSERT OR REPLACE INTO run_relics (game_start_time, player_id, ordinal, relic_id, floor_added)
				VALUES (?, ?, ?, ?, ?)",
                &[
                    Sv::Int(st),
                    Sv::Int(pid),
                    Sv::from(j),
                    Sv::from(r.id.as_str()),
                    Sv::from(r.floor_added_to_deck),
                ],
            )?;
        }
    }

    let empty_stats = Val {
        kind: Kind::Obj(Vec::new()),
        start: 0,
        end: 0,
    };
    let mut floor = 0i64;
    for (act_index, act) in run.map_point_history.iter().flatten().enumerate() {
        for (act_floor, mp) in act.iter().flatten().enumerate() {
            floor += 1;
            let (mut room_type, mut model_id, mut monsters, mut turns) =
                (Sv::Null, Sv::Null, Sv::Null, Sv::Null);
            if let Some(last) = mp.rooms.as_ref().and_then(|r| r.last()) {
                room_type = null_string(&last.room_type);
                model_id = Sv::from(&last.model_id);
                monsters = raw_json(&last.monster_ids);
                turns = Sv::from(last.turns_taken);
            }
            let rooms = marshal_rooms(&mp.rooms);
            let given: &[Val] = mp.player_stats.as_deref().unwrap_or(&[]);
            let stats: Vec<(&Val, &[u8])> = if given.is_empty() {
                // A map point with no per-player stats still gets its floor row.
                vec![(&empty_stats, b"{}")]
            } else {
                given.iter().map(|v| (v, v.raw(content))).collect()
            };
            for (stat_index, (val, raw)) in stats.iter().enumerate() {
                let mut ps = PlayerStats::default();
                let src: &[u8] = if given.is_empty() { b"{}" } else { content };
                let mut d = Dec::new(src);
                dec_stats(&mut d, val, &mut ps);
                if d.finish().is_err() {
                    continue; // one odd entry must not drop the run
                }
                let pid = match ps.player_id {
                    Some(id) => id,
                    None if given.is_empty() => 0,
                    None => stat_index as i64 + 1,
                };
                write_floor(
                    tx, st, floor, pid, act_index, act_floor, mp, &room_type, &model_id, &monsters,
                    &turns, &rooms, &ps, raw,
                )?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_floor(
    tx: &Connection,
    st: i64,
    floor: i64,
    pid: i64,
    act_index: usize,
    act_floor: usize,
    mp: &HistoryMapPoint,
    room_type: &Sv,
    model_id: &Sv,
    monsters: &Sv,
    turns: &Sv,
    rooms: &Sv,
    ps: &PlayerStats,
    raw: &[u8],
) -> Result<()> {
    let mut picked: Option<Vec<String>> = None;
    let mut skipped: Option<Vec<String>> = None;
    let mut relics_gained: Option<Vec<String>> = None;
    let mut potions_gained: Option<Vec<String>> = None;
    for c in ps.card_choices.iter().flatten() {
        if c.was_picked {
            picked.get_or_insert_with(Vec::new).push(c.card.id.clone());
        } else {
            skipped.get_or_insert_with(Vec::new).push(c.card.id.clone());
        }
    }
    for r in ps.relic_choices.iter().flatten() {
        if r.was_picked {
            relics_gained
                .get_or_insert_with(Vec::new)
                .push(r.choice.clone());
        }
    }
    for b in ps.list("bought_relics") {
        relics_gained.get_or_insert_with(Vec::new).push(b.clone());
    }
    for p in ps.potion_choices.iter().flatten() {
        if p.was_picked {
            potions_gained
                .get_or_insert_with(Vec::new)
                .push(p.choice.clone());
        }
    }
    for b in ps.list("bought_potions") {
        potions_gained.get_or_insert_with(Vec::new).push(b.clone());
    }

    exec(
        tx,
        "
					INSERT OR REPLACE INTO run_floors (game_start_time, floor, player_id, act_index, act_floor, map_point_type,
						room_type, model_id, monster_ids_json, rooms_json, turns_taken, current_hp, max_hp, current_gold,
						damage_taken, hp_healed, max_hp_gained, max_hp_lost, gold_gained, gold_spent, gold_lost, gold_stolen,
						cards_picked_json, cards_skipped_json, relics_gained_json, potions_gained_json, stats_json)
					VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Sv::Int(st),
            Sv::Int(floor),
            Sv::Int(pid),
            Sv::from(act_index),
            Sv::from(act_floor + 1),
            null_string(&mp.map_point_type),
            room_type.clone(),
            model_id.clone(),
            monsters.clone(),
            rooms.clone(),
            turns.clone(),
            Sv::from(ps.current_hp),
            Sv::from(ps.max_hp),
            Sv::from(ps.current_gold),
            Sv::from(ps.damage_taken),
            Sv::from(ps.hp_healed),
            Sv::from(ps.max_hp_gained),
            Sv::from(ps.max_hp_lost),
            Sv::from(ps.gold_gained),
            Sv::from(ps.gold_spent),
            Sv::from(ps.gold_lost),
            Sv::from(ps.gold_stolen),
            marshal_strings(&picked),
            marshal_strings(&skipped),
            marshal_strings(&relics_gained),
            marshal_strings(&potions_gained),
            raw_json(raw),
        ],
    )?;

    let choice = |kind: &str,
                  ordinal: usize,
                  item: &str,
                  upgrade: Sv,
                  ench: Sv,
                  picked: bool|
     -> Result<()> {
        exec(
            tx,
            "
						INSERT OR REPLACE INTO run_choices (game_start_time, floor, player_id, kind, ordinal, item_id, upgrade_level, enchantment_id, was_picked)
						VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[Sv::Int(st), Sv::Int(floor), Sv::Int(pid), Sv::from(kind), Sv::from(ordinal), null_string(item), upgrade, ench, Sv::from(picked)],
        )
    };
    for (i, c) in ps.card_choices.iter().flatten().enumerate() {
        choice(
            "card",
            i,
            &c.card.id,
            upgrade_level(c.card.current_upgrade_level),
            c.card.enchantment_id(),
            c.was_picked,
        )?;
    }
    for (i, r) in ps.relic_choices.iter().flatten().enumerate() {
        choice("relic", i, &r.choice, Sv::Null, Sv::Null, r.was_picked)?;
    }
    for (i, p) in ps.potion_choices.iter().flatten().enumerate() {
        choice("potion", i, &p.choice, Sv::Null, Sv::Null, p.was_picked)?;
    }
    for (i, a) in ps.ancient_choice.iter().flatten().enumerate() {
        choice("ancient", i, &a.text_key, Sv::Null, Sv::Null, a.was_chosen)?;
    }

    let item = |kind: &str, ordinal: usize, id: &str, detail: Sv| -> Result<()> {
        exec(
            tx,
            "
						INSERT OR REPLACE INTO run_floor_items (game_start_time, floor, player_id, kind, ordinal, item_id, detail)
						VALUES (?, ?, ?, ?, ?, ?, ?)",
            &[Sv::Int(st), Sv::Int(floor), Sv::Int(pid), Sv::from(kind), Sv::from(ordinal), null_string(id), detail],
        )
    };
    for (kind, list) in [
        ("card_upgraded", "upgraded_cards"),
        ("card_downgraded", "downgraded_cards"),
        ("relic_bought", "bought_relics"),
        ("potion_bought", "bought_potions"),
        ("colorless_bought", "bought_colorless"),
        ("potion_used", "potion_used"),
        ("potion_discarded", "potion_discarded"),
        ("relic_removed", "relics_removed"),
        ("rest_site_choice", "rest_site_choices"),
        ("completed_quest", "completed_quests"),
    ] {
        for (i, id) in ps.list(list).iter().enumerate() {
            item(kind, i, id, Sv::Null)?;
        }
    }
    for (i, c) in ps.cards_gained.iter().flatten().enumerate() {
        item("card_gained", i, &c.id, Sv::Null)?;
    }
    for (i, c) in ps.cards_removed.iter().flatten().enumerate() {
        item("card_removed", i, &c.id, Sv::Null)?;
    }
    for (i, c) in ps.cards_transformed.iter().flatten().enumerate() {
        item(
            "card_transformed",
            i,
            &c.original_card.id,
            null_string(&c.final_card.id),
        )?;
    }
    for (i, c) in ps.cards_enchanted.iter().flatten().enumerate() {
        item("card_enchanted", i, &c.card.id, null_string(&c.enchantment))?;
    }
    for (i, key) in ps.event_choices.iter().flatten().enumerate() {
        item("event_choice", i, key, Sv::Null)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_names() {
        assert_eq!(is_history_name("1792120868.run"), Some(false));
        assert_eq!(is_history_name("1792120868.run.backup"), Some(true));
        assert_eq!(is_history_name("x.run"), None);
        assert_eq!(is_history_name("1.json"), None);
        assert_eq!(
            is_history_name("+5.run"),
            Some(false),
            "ParseInt accepts a sign"
        );
    }

    #[test]
    fn head_errors_read_as_go_wrote_them() {
        assert_eq!(
            head_start_time(br#"{"start_time":"x"}"#).unwrap_err(),
            "json: cannot unmarshal string into Go struct field .start_time of type int64"
        );
        assert_eq!(head_start_time(br#"{"start_time":7}"#).unwrap(), Some(7));
        assert_eq!(head_start_time(b"{}").unwrap(), None);
        assert_eq!(
            head_start_time(b"{\"start_time\":").unwrap_err(),
            "unexpected end of JSON input"
        );
    }
}
