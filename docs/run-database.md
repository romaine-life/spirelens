# Run Database

`spirelens-db` builds one SQLite file out of everything this laptop knows
about Slay the Spire 2 runs, for two uses: out-of-game stats now, an in-game
run list later, and training data for a model that plays (see "Decision
records" in [run-recording.md](run-recording.md)).

The database is **derived**. The source files stay the source of truth and
are never modified; deleting the database and re-ingesting rebuilds it.

Code:

A Rust crate at the repository root (`Cargo.toml`, `src/`): the library's
`spirelens_db::run` is the program, and `src/main.rs` a thin `spirelens-db.exe` around it.

- `src/cli.rs`: the commands and their flags.
- `src/rundb/`: schema and migrations (`mod.rs`, `schema_v*.sql`), the three
  importers (`recording.rs`, `history.rs`, `spirelens.rs`), the derived `runs`
  table (`runs.rs`), `stats.rs`, `export.rs` and `backup.rs`.
- `src/runweb/`: the `serve` web page (`assets/index.html`, embedded), its JSON
  API, the current-build rule (`build.rs`) and the playlist files shared with
  the game (`playlists.rs`).
- `src/replayformat.rs`: the port of the pure recording-format logic in
  `Core/Replay/ReplayFormat.cs` and `DecisionFormat.cs`. Its tests repeat the
  C# test cases (`RunRecordingFormatTests`, `DecisionRecordFormatTests`).
  **Change both sides together**: a change to the timeline cut in C# needs the
  same change and test here.
- `src/gojson.rs`, `src/gopath.rs`, `src/goflag.rs`, `src/gotime.rs`,
  `src/tabwriter.rs`: the program was written in Go until 2026-12 (ATT-87), and
  its database rows, error text, flags and tables were Go's; these keep them so.

## Decisions

Made by the user on 2026-10-14:

- **SQLite never runs inside the hot-reloaded Core.** Native DLL locking and
  reload behavior rule it out. The importer is a standalone program in this
  repo, written in Rust with SQLite built in (rusqlite's bundled SQLite), so it
  needs no DLL. It was a Go program until 2026-12, converted under the
  one-language decision (ATT-49, ATT-87).
- **Storage lives on this laptop.** The default database is
  `%APPDATA%\SlayTheSpire2\SpireLens\spirelens.db` (plus its `-wal`/`-shm`).
  The raw recordings and stat records are backed up to the Synology NAS by
  `spirelens-db backup`, which also runs after every ingest (see "Backup to
  the NAS"). The database is rebuildable, so the NAS gets only a daily
  convenience snapshot of it.
- **Keep everything forever.** Abandoned branches are kept with
  `canonical = 0`. A source file that disappears keeps its rows.
- **The game's own history files are imported as summaries.** They carry no
  inputs, so they can never be replayed or used as training records.
- **SpireLens stat records** are linked at the run level, a handful of
  headline aggregate numbers are typed into columns, and the raw JSON is kept
  so the other ~2000 fields stay reachable with `json_extract`.

## Automatic import

The user approved this on 2026-10-14: SpireLens keeps the database current
by itself.

- **Where the tool lives:** on the user's PATH, where home-sync installs
  it (see "Installing and updating the tool"). SpireLens looks through the
  game's PATH and the user's PATH as the registry holds it now, so an install
  made while Steam was running is found without restarting Steam. It is
  optional. Workshop users will not have it, and SpireLens works the same
  without it.
- **When SpireLens starts it:** `Core/Replay/RunDatabaseImporter.cs` starts
  `spirelens-db ingest --quiet --log spirelens-db.log` in
  `%APPDATA%\SlayTheSpire2\SpireLens\` (`user://SpireLens/`, beside the
  database) with default paths:
  - **On every Core load** (game start and each hot reload). This picks up
    runs that ended while the tool was missing, or before a crash.
  - **After every run end.** The run-end path is `ReplayRecorder.OnRunEnded`,
    called from the existing `RunHistoryUtilities.CreateRunHistoryEntry`
    postfix. It runs after the game has written `history/{start_time}.run`
    and the stats record has been saved. The launch is queued behind the
    recorder's pending writes (header rewrite, decision-segment gzip) on the
    recorder's ordered background chain. This happens even when run
    recording is disabled.
  - No new Harmony target was added.
- **How it is started:**
  - Both triggers wait 5 seconds first, so writes that land just after the
    trigger are on disk.
  - The process runs with no window, at below-normal priority, and is never
    waited on. The game thread only queues work.
  - Failures are logged as warnings and swallowed.
  - `Core.Shutdown` cancels launches that are still pending, so a hot reload
    never leaves a stray launch behind; the new Core load starts its own.
- **A missing exe** is logged once per Core load, at debug level
  (`CUS_DEBUG`), then skipped.
- **One ingest at a time:**
  - `ingest` takes an exclusive OS lock on `spirelens.db.ingest.lock` and
    exits quietly when another ingest holds it. The OS releases the lock when
    the process exits, so a crash cannot leave a stale lock.
  - SQLite's `busy_timeout` covers any other reader or writer.
  - Ingest is incremental, so a launch that finds nothing new takes well
    under a second.
- **Backup:** after the import, still holding the lock, the same process
  backs up to the NAS ("Backup to the NAS"). An unreachable NAS adds one
  line to the log and nothing else.
- **Seeing what happened:** `spirelens-db.log`, beside the database, holds every
  background run's import and backup as timed log lines, appended (see `--log`
  under Commands). It ships to the NAS's log pile as `spirelens-db`, so
  `search logs --app spirelens-db` finds a run on any PC.
- **Turning it off:** set `SPIRELENS_DISABLE_AUTO_IMPORT=1`. It is read at
  each launch.

### Installing and updating the tool

A merge releases it: pipeline-templates' release suite builds
the `spirelens-db` crate (`Cargo.toml`) and publishes
`spirelens-db-windows-amd64.exe` as its own release asset, beside the mod's
`SpireLens-windows.zip` and never inside it, so it never reaches the
Workshop. home-sync then installs it on every home PC as `spirelens-db.exe`,
on the user's PATH (the `spirelens-db` tool in shell-config-profile-home's
`machine/state.json`). `spirelens-db version` names the release a PC has.

While CI is off, releases are made by hand, and the tool gets a new version only
when its own code changes (`src`, `Cargo.toml`, `Cargo.lock`, `.cargo`). A release
that leaves those alone attaches the previous exe unchanged, so its version can
be older than the release it is in, and there is nothing to install. The check
is in `CLAUDE.md`, "Forgejo workflow".

The game keeps launching whatever exe is installed. A newer tool migrates the
database on its first run. An older tool refuses a database with a newer
schema, and that error lands in `spirelens-db.log`.

## Commands

From a checkout, run it with `cargo run -- <command>`.

```text
spirelens-db ingest [--db path] [--replays dir] [--history dir]... [--no-history]
                    [--spirelens-runs dir] [--force] [--quiet] [--log file]
                    [--no-backup] [--backup-to dir]
spirelens-db backup [--db path] [--backup-to dir] [--replays dir]
                    [--spirelens-runs dir] [--no-db-snapshot] [--quiet] [--log file]
spirelens-db stats [--db path]
spirelens-db export-decisions --out file.jsonl [--db path] [--drop-hidden]
                    [--include-abandoned] [--finished-only] [--kinds a,b]
spirelens-db serve [--addr 127.0.0.1:8737] [--db path] [--replays dir]
                    [--playlists dir] [--game-dir dir] [--no-ingest]
```

Default paths come from `%APPDATA%\SlayTheSpire2`, or `~/.local/share/SlayTheSpire2` on Linux:

| flag | default |
| --- | --- |
| `--db` | `SpireLens\spirelens.db` |
| `--replays` | `SpireLens\replays` |
| `--spirelens-runs` | `SpireLens\runs` |
| `--history` | every `steam\<steamid>\profileN\saves\history` and `steam\<steamid>\modded\profileN\saves\history` |

Pass an empty string (`--replays ""`) or `--no-history` to skip a source.

### ingest

`ingest` is incremental and idempotent. It is safe to run while the game is
running: it only reads, and a recording that is still being written is
re-read on the next ingest because its fingerprint will have changed.

- **History and SpireLens files** are tracked in `source_files` by size and
  mtime. A file whose size and mtime match is not opened. A touched file
  whose sha256 still matches is not re-imported.
- **Recording directories** are fingerprinted by a hash of every file's
  `(path, size, mtime)`. A changed directory is re-imported whole: its rows in
  the recording tables are deleted and rewritten in one transaction.
- **`runs` is rebuilt** from the source tables at the end of every ingest.
- `--force` re-imports everything.
- Only one ingest runs at a time (see "Automatic import"). A second one
  prints a line and exits 0.
- `--log file` appends the command's events to that file as the estate's
  log line (AHT-204, log-ship's `docs/app-logs.md`): `ingest started`, a
  `source ingested` line per source with its counts, `ingest summary`, the
  backup's line (`backup ok`, `backup unreachable`, ...), and `ingest finished`
  or `ingest failed error=...`, each with its time; past 1 MiB the file moves to
  `.old`. Error and warning text is masked with logline's `Redact`. The console
  keeps its report. The background import uses it.

It never aborts on bad input. A malformed or unreadable file is skipped with
a warning, and is counted under `failed` in the summary. Torn lines, which
the recorder can leave as the last line after a crash, are skipped and
counted. A truncated gzip segment keeps the records read before the
truncation. Only database errors abort the ingest.

Memory: `events.jsonl` is streamed, and only envelopes are kept (payloads
are kept only for `save_point`, `load`, `combat_replay_file` and `run_end`).
Decision segments are streamed record by record straight into the
database.

### stats

`stats` prints headline queries: runs by source, overall win rate, by
character, by ascension, most-picked reward cards, cards in winning decks,
deadliest encounters, most-played cards (SpireLens), decision-record counts
by kind, and a per-recording summary. The queries live in
`src/rundb/stats.rs` and serve as worked examples of the schema.

### export-decisions

`export-decisions` writes one JSON object per line, in run then `dseq` order:

```text
game_start_time, dseq, event_seq, canonical, format_version, t, kind, phase, player,
context {floor, act, coord, in_combat, run_time},
state, options, options_complete, selection, chosen, chosen_index, chosen_indexes,
hidden          (omitted with --drop-hidden)
notes,
labels {outcome, win, character, ascension, floor_reached, killed_by, game_version, game_commit}
```

The record fields are the recorder's own (see "Record shape" in
[run-recording.md](run-recording.md)). `labels` are the run's final result
from the `runs` table. `labels.win` is null while a run is in progress.

- By default only canonical records are written: the timeline the run
  actually followed. Use `--include-abandoned` to add save-scummed and
  restarted branches; those records have `canonical: false`.
- `--drop-hidden` removes `hidden` (true draw-pile order and monster moves).
  A trainer of a fair player should use it.
- `net_state` is not exported, and is not stored in the database. It is
  build-specific; read it from the recording if needed.

## Backup to the NAS

The user decided this on 2026-10-16. The raw files are the irreplaceable
part, so they are copied to the Synology NAS. Nothing on the NAS is ever
deleted.

**Where it goes.** The default is `\\NelsonNAS\files\Games\SpireLens\`. It is
the UNC path rather than the `S:` drive letter, so it works without the
mapping. On Linux the default is the same share at its mount,
`/mnt/files/Games/SpireLens`. Precedence:

1. `--backup-to <dir>` on the command line;
2. `backup_to` in `spirelens-db.json` next to the database
   (`%APPDATA%\SlayTheSpire2\SpireLens\spirelens-db.json`), for example
   `{"backup_to": "\\\\NelsonNAS\\files\\Games\\SpireLens"}`;
3. the default above.

An empty string at either level disables backups.

**What is copied:**

| local | NAS |
| --- | --- |
| `SpireLens\replays\**` | `<dest>\replays\**` |
| `SpireLens\runs\*.json` (stat records; `*.bak` repair copies are skipped) | `<dest>\runs\` |
| `spirelens.db`, at most once per local day | `<dest>\db\spirelens-YYYY-MM-DD.db.gz` (the newest 5 are kept) |

**Rules:**

- **Incremental.** A file is copied when it is new, or when its size or
  mtime changed. The copy gets the local mtime, so the next run skips it.
  Snapshots, `.mcr` files and closed decision segments never change, so each
  is copied once.
- **Never deletes or truncates on the NAS** (keep everything). A file deleted
  locally stays on the NAS.
  - An append-only file (`events.jsonl`, a plain `.jsonl` segment) that is
    *smaller* locally than on the NAS was damaged or replaced locally. The
    NAS copy is kept, and the local one is saved beside it as
    `<name>.local-<UTC time>`.
  - A plain decision segment that was gzipped locally keeps its plain copy
    on the NAS beside the `.gz`. Both hold the same records, and a reader
    deduplicates by `dseq`.
- **No torn copies.** Every file is copied to `<name>.partial-<pid>`, flushed,
  stamped, then renamed. A partial copy never looks complete.
  - Files of an in-progress run (`events.jsonl`, the open segment) are still
    copied. At worst the copy ends in a torn last line, which every reader
    already skips, and the next backup recopies the grown file.
  - Local in-flight `*.tmp` files are skipped.
- **Database snapshot.** `VACUUM INTO` a local temp file (a consistent copy
  even while the game imports), gzipped to the NAS through a temp name.
  Older dated snapshots beyond the newest 5 are removed. That is the only
  thing backup ever deletes, and only files matching
  `spirelens-YYYY-MM-DD.db.gz` in `<dest>\db\`.
- **Unreachable NAS** (offline, VPN, asleep): the probe times out after 15
  seconds, the run logs `backup skipped: NAS unreachable (...)` and exits
  0. The next run catches up.
- **Locking.** `backup` takes the same lock as `ingest`, so the two never
  overlap. Every `ingest` (including the unattended one the game starts)
  backs up after importing, under that lock. Use `--no-backup` to skip it.
- **Status.** Each run writes `last-backup.json` next to the database
  (status, files and bytes copied, duration, last success). The `serve` page
  header shows `Last backup: <time> (<n> files)` or
  `backup skipped: NAS unreachable`.

## Run browser and playlists (`serve`)

`spirelens-db serve` is a local web page for filtering runs and building
replay playlists. The in-game replay player plays them (see
[replay-player.md](replay-player.md), "Playlists"). The user approved it on
2026-10-16.

```bash
spirelens-db serve            # then open http://127.0.0.1:8737/
```

- **It binds a loopback address only.** Any other `--addr` is refused.
  There is no authentication. Everything, page included, is embedded in the
  binary, so there are no CDN or network calls.
  - Requests whose `Host` is not loopback are refused, which stops
    DNS-rebinding pages.
  - Every state-changing request must carry an `X-SpireLens` header. A
    cross-site page cannot add one without a CORS preflight, and the server
    never grants one.
- **Before serving**, it runs one incremental ingest. If the ingest lock is
  held (another ingest is running), it skips the ingest and serves the data
  as it is, and the page says so. **Refresh data** on the page runs another
  ingest. `--no-ingest` skips it.

### The page

- **Filters** (the user asked for a compact default on 2026-10-16):
  - Always shown, on one row: character, outcome (win, loss, abandoned,
    unfinished), and **Recorded on current game version** (off by default;
    see "Which runs are playable").
  - Everything else is added with **+ Add filter**. A hidden filter applies
    no restriction. An added filter shows as a removable chip with a
    starting value:

    | filter | starting value |
    | --- | --- |
    | ascension range | the highest ascension in the database |
    | date range (local dates) | the last 30 days |
    | floor-reached range | 1 to the highest floor |
    | killed by | the most common killer |
    | **picked card** (at a card reward, game history) | empty |
    | **has relic** (in the final relics, game history) | empty |
    | source | recorded (or game history only) |

  - Picked card and has relic autocomplete from the database and accept a
    plain name ("defy") or an id (`CARD.DEFY`).
  - The browser remembers the filters, including which optional ones are
    added, in `localStorage`. The page works the same when storage is
    unavailable. **Reset filters** returns to the compact default and
    forgets them.
- **Results table**, sortable by any column:
  - date, character, ascension, outcome, floor, killed by;
  - deck size, relic count, damage taken (history), run time, canonical
    decisions (recordings);
  - replay status: "✓ playable", or the reason it is not.

  Each playable run has a **Play** button.
- **Selection:** a checkbox per recorded run, and **Select all filtered
  replayable**. Then **Save N as playlist** (named), or **Play selection
  now**.
- **Playlists panel:**
  - every playlist with its playable/total count, **Play now**, **Rename**
    and **Delete**;
  - expand a playlist to reorder its runs (drag, or ↑/↓), remove runs, or
    **Add selected runs**;
  - each run shows whether it is playable on the current build.
- **After Play now**, the page says the request was sent. It then opens
  `GET /api/play/events`, a server-sent event stream: `serve` watches the
  playlists directory and pushes `{"pending": ...}` whenever `play-now.json`
  appears, changes or disappears. When it disappears the page says the game
  picked it up.
  After about 10 seconds it says "the game hasn't picked it up (is it at the
  main menu?)".

### Which runs are playable

The page calls this **Recorded on current game version**: the filter, the
rule line at the top, and the reasons in the replay column all use that
wording. A run is playable when it has a recording whose header `game.commit` equals
the current game's commit (case-insensitive) **and** whose
`game.model_id_hash` equals the current game's model-id hash. That is the
rule the in-game player applies (`ReplayVersionGate.Check`). The run's
`replays/<game_start_time>/` directory must also exist and hold at least one
snapshot.

The current build is worked out outside the game, so it is a best guess:

- **The commit** comes from the installed game's `release_info.json`. The
  install is found through Steam: the `SteamPath` registry value, then every
  library in `libraryfolders.vdf`. `--game-dir` overrides that.
- **The model-id hash** is computed by the running game and is not on disk.
  It is taken from the newest recording made on that commit. If no recording
  exists on the installed commit, nothing is marked playable, and the page
  says to play one run on the new build first.
- **If the install cannot be found**, the newest recording's commit and hash
  are assumed to be current, and the page says so.

The page shows which rule it used. The game re-checks every run itself and
skips incompatible ones, so a wrong guess costs a skipped run, never a bad
replay.

### Playlist files (contract with the game)

The directory is `%APPDATA%\SlayTheSpire2\SpireLens\playlists\`. `serve`
creates it if it is missing.

**Playlists.** There is one file per playlist, `<slug>.json`. The slug is the
name in lower-case ASCII letters and digits, with every other run of
characters turned into `-`, at most 60 characters. A clash gets `-2`, `-3`,
and so on. `play-now` is reserved. Renaming a playlist renames its file.

```json
{
  "format_version": 1,
  "name": "Regent wins",
  "created_at_utc": "2026-10-16T15:24:14Z",
  "updated_at_utc": "2026-10-16T15:24:14Z",
  "filter": { "character": "CHARACTER.REGENT", "outcomes": ["win"] },
  "runs": [
    { "game_start_time": 1792120868, "label": "2026-10-15 Regent A10 WIN f49" }
  ]
}
```

- `filter` is informational: the page filter the playlist was saved from,
  in the page's own filter shape. It may be `null`.
- `runs` is in play order. Only recorded runs (with a
  `replays/<game_start_time>/` directory) are written. Others are dropped,
  and the page reports them. The game re-checks build compatibility itself
  and skips runs that do not match.
- `label` is `<local date> <Character> A<ascension> <WIN|LOSS|ABANDONED|UNFINISHED> f<floor>`.
  Missing parts are left out.

**Play now.** The page writes `play-now.json` in the same directory, in one
of two shapes: a saved playlist by slug, or an ad-hoc list (one run for a
row's **Play** button).

```json
{ "format_version": 1, "requested_at_utc": "2026-10-16T15:24:14Z", "playlist": "regent-wins" }
{ "format_version": 1, "requested_at_utc": "2026-10-16T15:24:14Z",
  "runs": [ { "game_start_time": 1792120868, "label": "2026-10-15 Regent A10 WIN f49" } ] }
```

The game consumes the file (reads it, then deletes it). A new request
replaces one the game has not read yet.

**Writing.** Every file is written atomically: a temp file
`.<name>.<random>.tmp` in the same directory, flushed, then renamed over the
target. The rename is retried briefly in case the game has the file open.
Temp names do not end in `.json`, so a reader that lists `*.json` never sees
a partial file. Timestamps are UTC, `YYYY-MM-DDTHH:MM:SSZ`.

## Sources

### Recordings (`replays/<start_time>/`)

The format is described in [run-recording.md](run-recording.md).

- `header.json` becomes one `recordings` row. A missing or malformed header
  still imports the events and decisions (`header_ok = 0`).
- `events.jsonl` is parsed with `replayformat.ParseEnvelope`, then
  `BuildCanonicalTimeline` runs on it. Every event is either on the
  canonical path or on a branch cut by a load.
  - `recording_event_counts` holds the total and canonical count per event
    type.
  - `recording_branches` has one row per cut, with the load's `reason`, and
    `cut_run_end` set when the cut removed a `run_end` (a death undo).
  - `recording_save_points` and `recording_combats` index the snapshots and
    `.mcr` files.
- `decisions/s<anchor>[.<n>].jsonl[.gz]` becomes one `decisions` row per
  record, read in anchor order, then closed parts, then the open plain
  segment.
  - `canonical` is 1 exactly when the record's `event_seq` is on the
    canonical path (`DecisionFormat.CanonicalRecords`).
  - `event_found = 0` flags a record whose event line is missing (for
    example a torn last line).
  - If a `dseq` repeats, the later part wins.
- `canonical_outcome` is the outcome of the last `run_end` on the canonical
  path. `death_undone` is set when some branch cut a `run_end`.

### Game history (`saves/history/*.run`)

These files are the game's `RunHistory` JSON, written at run end and named
`{start_time}.run`.

- The same run appears more than once. The game keeps `.run.backup` copies,
  and the modded profiles were seeded from the vanilla ones, so
  `profile1\…\X.run` and `modded\profile1\…\X.run` are the same run. Runs
  are deduplicated by `start_time` read from the JSON.
- Which copy is used: a real `.run` beats a `.run.backup`, then the newest
  mtime, then the path. The other copies are marked `duplicate` in
  `source_files`, and `history_runs.copy_paths` lists them all. If the copies
  differ in content, a warning is printed and the count is reported as
  `runs_with_differing_copies`; on 2026-10-14 every copy was byte-identical.
- A file contains:
  - `history_runs`: run-level fields plus `raw_json`;
  - `run_players`: one row per player (multiplayer runs have two);
  - `run_floors`: one row per map point per player, with HP, gold and the
    room's encounter or event;
  - `run_choices`: what was offered and whether it was picked: card
    rewards, relic and potion choices, and Ancient options;
  - `run_floor_items`: what happened on a floor: cards gained, removed,
    upgraded, transformed or enchanted, things bought, potions used, rest
    site and event choices;
  - `run_deck` and `run_relics`: the final deck and relics.
- `floor` is the map point's 1-based index over the whole run. It matches
  SpireLens's `floor_reached` for the last floor.
- The history file flattens every card reward screen on a floor into one
  `card_choices` list, so `run_choices.ordinal` is a position in that list,
  not a reward-set id.

### SpireLens stat records (`runs/*.json`)

The shape is `Core/RunData.cs`. Only `*.json` files are read; `*.json.*.bak`
repair backups are ignored.

- `spirelens_runs` has one row per file, keyed by `run_id`, with the whole
  file in `raw_json`. Files without `game_start_time` are kept but are not
  linked to a run.
- `spirelens_card_aggregates` is keyed by the per-instance key
  (`CARD.STRIKE_IRONCLAD#3`), split into `card_id` and `instance_number`.
  - Typed columns: plays, damage, block, draws, energy, kills,
    `floor_added`, `removed`.
- `spirelens_relic_aggregates` is keyed by relic id. It holds activations,
  energy, draws, block and healing (healing can be fractional).
- Neither aggregate table has its own `raw_json`. Each aggregate already sits
  verbatim in its run's `spirelens_runs.raw_json`, under `$.aggregates` or
  `$.relic_aggregates` keyed by `instance_key` or `relic_id`. Schema v2
  dropped the per-aggregate copies (see "Example queries" for reaching a
  field that has no column).
- Older SpireLens builds minted a new record on every Continue, so several
  records can share a `game_start_time`. `runs.spirelens_run_id` picks the
  one the recording header names, or else the most recently updated.

## Schema

`schema_version` records each applied migration. Migrations are listed in
`src/rundb/mod.rs` (the SQL in `src/rundb/schema_v*.sql`). They are **additive and append-only**: never edit
a shipped one, add a new version. A database newer than the tool is
refused. A migration that frees a lot of space is followed by a `VACUUM`, so
the file actually shrinks; this happens once, on the first run of a newer
tool.

| version | change |
| --- | --- |
| 1 | Initial schema. |
| 2 | Dropped `raw_json` from `spirelens_card_aggregates` and `spirelens_relic_aggregates`. It duplicated `spirelens_runs.raw_json`. |
| 3 | Added `taken_over_from_game_start_time` and `taken_over_at_floor` to `recordings` and `spirelens_runs`: the tag of a run taken over from a replay (docs/replay-player.md, "Taking over"). NULL for every other run. |

| table | key | what |
| --- | --- | --- |
| `runs` | `game_start_time` | One row per game run, merged from all sources (see below). |
| `source_files` | `path` | Ingest bookkeeping: kind, size, mtime, fingerprint, status (`ok`, `duplicate`, `error`), message. |
| `history_runs` | `game_start_time` | Game history run-level fields plus `raw_json`. |
| `run_players` | `(game_start_time, player_id)` | Character, badges, potions. |
| `run_floors` | `(game_start_time, floor, player_id)` | Per-floor history. |
| `run_choices` | `(game_start_time, floor, player_id, kind, ordinal)` | Offered or picked (`card`, `relic`, `potion`, `ancient`). The view `run_card_choices` holds the cards only. |
| `run_floor_items` | `(game_start_time, floor, player_id, kind, ordinal)` | Floor events (`card_gained`, `card_removed`, `relic_bought`, and so on). |
| `run_deck`, `run_relics` | `(game_start_time, player_id, ordinal)` | Final deck and relics. |
| `recordings` | `game_start_time` | Header fields and timeline and decision counts. |
| `recording_event_counts` | `(game_start_time, type)` | Total and canonical events per type. |
| `recording_branches` | `(game_start_time, ordinal)` | Each load that cut events. |
| `recording_save_points`, `recording_combats` | `(game_start_time, seq)` | Snapshot and `.mcr` index, with `canonical`. |
| `decisions` | `(game_start_time, dseq)` | Decision records: indexed fields plus `state_json`, `options_json`, `chosen_json`, `hidden_json`, and so on. |
| `spirelens_runs` | `run_id` | SpireLens records plus `raw_json`. |
| `spirelens_card_aggregates` | `(run_id, instance_key)` | Per physical card. |
| `spirelens_relic_aggregates` | `(run_id, relic_id)` | Per relic. |

**How `runs` is merged.** The key is the game's `start_time`. It is the
history file name, the replays directory name and SpireLens's
`game_start_time`. For each column, the first source that has a value wins:

- `character`, `ascension`: history (`players[0]`), then recording, then
  SpireLens.
- `seed`, `game_mode`, `game_version`: history, then recording.
  `game_commit` comes only from the recording.
- `outcome`:
  1. The recording's canonical `run_end`, if there is one.
  2. `in_progress`, if the recording undid a death. The history file still
     says `loss` until the run really ends.
  3. Otherwise history: `win`, then `abandoned` if `was_abandoned`, else
     `loss`.
  4. Then the recording header, then SpireLens.
- `floor_reached`: history's map-point count, then the recording. After a
  death undo, the recording's canonical maximum is used.
- `killed_by`: the history encounter, else the history event. It is null
  while a run is in progress.
- `recorded_build_matches_current` is never written by ingest. It is left for
  a build-aware tool to fill.

## Example queries

```sql
-- Win rate per character at A10
SELECT character, count(*) runs, sum(outcome = 'win') wins
FROM runs WHERE ascension = 10 AND outcome IN ('win','loss','abandoned')
GROUP BY character;

-- Pick rate of a card when offered
SELECT sum(was_picked) * 1.0 / count(*) FROM run_card_choices WHERE card_id = 'CARD.DEFY';

-- HP lost per elite fight, by encounter
SELECT model_id, avg(damage_taken), count(*) FROM run_floors
WHERE room_type = 'elite' GROUP BY model_id ORDER BY 2 DESC;

-- A SpireLens aggregate field that has no column: read it from the run's raw JSON
SELECT a.card_id, sum(json_extract(j.value, '$.times_discarded'))
FROM spirelens_card_aggregates a
JOIN spirelens_runs s USING (run_id)
JOIN json_each(s.raw_json, '$.aggregates') j ON j.key = a.instance_key
GROUP BY a.card_id;

-- Canonical combat decisions of one run
SELECT dseq, kind, chosen_index, option_count FROM decisions
WHERE game_start_time = 1791840595 AND canonical = 1 AND phase = 'combat';
```

## Known limits

- **Size.** About 392 MB on 2026-10-14, after schema v2 (it was 605 MB with
  the per-aggregate copies). The largest part is the SpireLens runs'
  `raw_json` (about 240 MB). Decision records add about 37 MB per 7k
  records.
- **Multiplayer history.** `runs.character` is `players[0]`, and the file
  does not say which player was local. `run_floors`, `run_deck` and the other
  per-player tables keep every player.
- **Recordings without a history file** are in-progress runs, or runs the
  game never closed. Their `runs` row comes from the recording header and the
  canonical timeline.
