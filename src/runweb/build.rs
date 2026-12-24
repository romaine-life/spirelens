//! The game build a recording must match to be replayable.
//!
//! The rule (the same one the in-game player applies, ReplayVersionGate.Check in
//! Core/Replay/Playback/ReplayPlaybackPlan.cs): a recording plays only when its header's
//! game.commit equals the running game's commit (case-insensitive) AND its
//! game.model_id_hash equals the running game's ModelIdSerializationCache.Hash.
//!
//! From outside the game:
//!   - the commit is read from the installed game's release_info.json when the install can
//!     be found (the same file the recorder stamps headers from);
//!   - the model_id_hash is computed by the running game and is not on disk, so it is taken
//!     from the newest recording made on that commit. If no recording exists on the
//!     installed commit, nothing is marked playable;
//!   - if the install cannot be found, the newest recording's commit and hash are assumed to
//!     be current, and the page says so.
//!
//! The game re-checks every run itself and skips incompatible ones, so a wrong guess here
//! costs a skipped run, never a bad replay.

use std::collections::HashSet;
use std::fs;

use rusqlite::Connection;

use crate::gojson::{self, Dec, W};
use crate::gopath;

#[derive(Clone, Debug, Default)]
pub struct CurrentBuild {
    pub known: bool,
    pub commit: String,
    pub version: String,
    pub model_id_hash: String,
    pub source: String,
    pub note: String,
    pub install_dir: String,
}

impl CurrentBuild {
    pub fn write_json(&self, w: &mut W) {
        let mut first = true;
        w.b.push(b'{');
        w.key(&mut first, "known");
        w.boolean(self.known);
        w.key(&mut first, "commit");
        w.str(&self.commit);
        w.key(&mut first, "version");
        w.str(&self.version);
        w.key(&mut first, "model_id_hash");
        w.str(&self.model_id_hash);
        w.key(&mut first, "source");
        w.str(&self.source);
        w.key(&mut first, "note");
        w.str(&self.note);
        if !self.install_dir.is_empty() {
            w.key(&mut first, "install_dir");
            w.str(&self.install_dir);
        }
        w.b.push(b'}');
    }
}

const GAME_FOLDER_NAME: &str = "Slay the Spire 2";

fn has_release(dir: &str) -> bool {
    fs::metadata(gopath::os_path(&gopath::join2(dir, "release_info.json"))).is_ok()
}

/// os.UserHomeDir.
fn user_home_dir() -> Option<String> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var(var).ok().filter(|h| !h.is_empty())
}

/// Every `"path"   "<value>"` in a libraryfolders.vdf, its `\\` read as `\`.
fn vdf_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("\"path\"") {
        let after = &rest[i + 6..];
        // RE2's \s: tab, newline, form feed, carriage return and space.
        let ws = after.len()
            - after
                .trim_start_matches([' ', '\t', '\n', '\r', '\x0c'])
                .len();
        if ws == 0 || !after[ws..].starts_with('"') {
            rest = &rest[i + 6..];
            continue;
        }
        let value = &after[ws + 1..];
        match value.find('"') {
            Some(end) if end > 0 => {
                out.push(value[..end].replace(r"\\", r"\"));
                rest = &value[end + 1..];
            }
            _ => rest = &rest[i + 6..],
        }
    }
    out
}

/// The Slay the Spire 2 install directory, or "". Order: the explicit dir, then every Steam
/// library listed in libraryfolders.vdf (Steam's path from the registry, then the defaults).
pub fn find_game_install(explicit: &str) -> String {
    if !explicit.is_empty() {
        return if has_release(explicit) {
            explicit.to_string()
        } else {
            String::new()
        };
    }
    let mut roots = Vec::new();
    if let Some(p) = super::sys::steam_path_from_registry().filter(|p| !p.is_empty()) {
        roots.push(p);
    }
    if cfg!(windows) {
        roots.push(r"C:\Program Files (x86)\Steam".to_string());
        roots.push(r"C:\Program Files\Steam".to_string());
    }
    if let Some(home) = user_home_dir() {
        // ~/.steam/steam is Steam's own link to its folder, wherever the package put it
        // (Debian and Ubuntu use ~/.steam/debian-installation).
        roots.push(gopath::join(&[&home, ".steam", "steam"]));
        roots.push(gopath::join(&[&home, ".local", "share", "Steam"]));
    }
    let mut seen = HashSet::new();
    for root in roots {
        let mut libs = vec![root.clone()];
        for vdf in [
            gopath::join(&[&root, "steamapps", "libraryfolders.vdf"]),
            gopath::join(&[&root, "config", "libraryfolders.vdf"]),
        ] {
            if let Ok(b) = fs::read(gopath::os_path(&vdf)) {
                libs.extend(vdf_paths(&gojson::lossy(&b)));
            }
        }
        for lib in libs {
            let dir = gopath::join(&[&lib, "steamapps", "common", GAME_FOLDER_NAME]);
            let key = gopath::clean(&dir).to_lowercase();
            if !seen.insert(key) {
                continue;
            }
            if has_release(&dir) {
                return dir;
            }
        }
    }
    String::new()
}

/// The rule documented at the top of this module.
pub fn detect_current_build(db: &Connection, game_dir: &str) -> CurrentBuild {
    let mut b = CurrentBuild::default();
    let install = find_game_install(game_dir);
    let (mut commit, mut version) = (String::new(), String::new());
    if !install.is_empty()
        && let Ok(raw) = fs::read(gopath::os_path(&gopath::join2(
            &install,
            "release_info.json",
        )))
        && let Ok(v) = gojson::parse(&raw)
    {
        let mut d = Dec::new(&raw);
        let (mut c, mut ver) = (String::new(), String::new());
        d.object(
            &v,
            "releaseInfo",
            "runweb.releaseInfo",
            &["commit", "version"],
            |d, f, v| match f {
                "commit" => d.string(v, &mut c),
                _ => d.string(v, &mut ver),
            },
        );
        if d.finish().is_ok() && !c.is_empty() {
            b.install_dir = install.clone();
            commit = c;
            version = ver;
        }
    }

    let mut recs: Vec<(String, String, String)> = Vec::new();
    if let Ok(rows) = crate::rundb::query_all(
        db,
        "
		SELECT game_commit, coalesce(game_version, ''), coalesce(model_id_hash, '')
		FROM recordings WHERE header_ok = 1 AND game_commit IS NOT NULL
		ORDER BY game_start_time DESC",
        &[],
    ) {
        for r in rows {
            recs.push((
                r[0].ns().unwrap_or_default(),
                r[1].ns().unwrap_or_default(),
                r[2].ns().unwrap_or_default(),
            ));
        }
    }

    const HASH_NOTE: &str = "The model-id hash is computed by the running game and is not on disk, so it is taken from the newest recording made on that commit.";
    if !commit.is_empty() {
        b.commit = commit.clone();
        b.version = version.clone();
        if let Some(r) = recs.iter().find(|r| eq_fold(&r.0, &commit)) {
            b.model_id_hash = r.2.clone();
        }
        if !b.model_id_hash.is_empty() {
            b.known = true;
            b.source = "installed game + newest recording on that commit".into();
            b.note = format!(
                "Current build: the installed game, {version} (commit {commit}), from release_info.json. {HASH_NOTE}"
            );
        } else {
            b.source = "installed game (no recording on it yet)".into();
            b.note = format!(
                "The installed game is {version} (commit {commit}), and no recording has been made on it yet, so no recording can match it: nothing is marked playable. Play one run on this build to record it."
            );
        }
    } else if let Some(r) = recs.first() {
        b.known = true;
        b.commit = r.0.clone();
        b.version = r.1.clone();
        b.model_id_hash = r.2.clone();
        b.source = "newest recording (game install not found)".into();
        b.note = format!(
            "The game install was not found, so the current build is assumed to be the newest recording's: {} (commit {}). If the game has updated since, the game will skip the runs that no longer match.",
            b.version, b.commit
        );
    } else {
        b.source = "unknown".into();
        b.note = "No game install and no recordings were found, so no run can be marked playable."
            .into();
    }
    b
}

/// strings.EqualFold for commit hashes.
fn eq_fold(a: &str, b: &str) -> bool {
    a.chars().count() == b.chars().count()
        && a.chars().zip(b.chars()).all(|(x, y)| {
            x == y
                || super::query::go_lower(&x.to_string()) == super::query::go_lower(&y.to_string())
        })
}

/// Whether a run can be played on the current build, and why not when it cannot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Replayability {
    pub replayable: bool,
    /// Why not, or an informational note when replayable.
    pub reason: String,
}

impl Replayability {
    pub fn write_fields(&self, w: &mut W, first: &mut bool) {
        w.key(first, "replayable");
        w.boolean(self.replayable);
        if !self.reason.is_empty() {
            w.key(first, "reason");
            w.str(&self.reason);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RecordingFacts {
    pub has_recording: bool,
    pub dir_exists: bool,
    pub header_ok: bool,
    pub snapshots: i64,
    pub commit: String,
    pub version: String,
    pub model_id_hash: String,
    pub mid_run: bool,
}

fn or_q(s: &str) -> &str {
    if s.is_empty() { "?" } else { s }
}

pub fn check_replayable(f: &RecordingFacts, cur: &CurrentBuild) -> Replayability {
    let no = |reason: String| Replayability {
        replayable: false,
        reason,
    };
    if !f.has_recording {
        return no("not recorded (game history only)".into());
    }
    if !f.dir_exists {
        return no("recording directory is missing".into());
    }
    if !f.header_ok {
        return no("recording header is unreadable".into());
    }
    if f.snapshots == 0 {
        return no("no snapshots (recorded before snapshots were captured)".into());
    }
    if f.commit.is_empty() || f.model_id_hash.is_empty() {
        return no("recording does not name its game build".into());
    }
    if !cur.known || cur.model_id_hash.is_empty() {
        return no("current game version unknown".into());
    }
    if !eq_fold(&f.commit, &cur.commit) {
        return no(format!(
            "not recorded on current game version: recorded on {} ({}), current is {} ({})",
            or_q(&f.version),
            f.commit,
            or_q(&cur.version),
            cur.commit
        ));
    }
    if f.model_id_hash != cur.model_id_hash {
        return no(format!(
            "not recorded on current game version: same commit, but the game content differs (model_id_hash {}, current {})",
            f.model_id_hash, cur.model_id_hash
        ));
    }
    let mut r = Replayability {
        replayable: true,
        reason: String::new(),
    };
    if f.mid_run {
        r.reason = "recording started mid-run; plays from its earliest snapshot".into();
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_replayable_matches_go() {
        let cur = CurrentBuild {
            known: true,
            commit: "41cef1ea".into(),
            version: "v0.111.0".into(),
            model_id_hash: "1568834832".into(),
            ..Default::default()
        };
        let good = RecordingFacts {
            has_recording: true,
            dir_exists: true,
            header_ok: true,
            snapshots: 3,
            commit: "41CEF1EA".into(),
            version: "v0.111.0".into(),
            model_id_hash: "1568834832".into(),
            mid_run: false,
        };
        let r = check_replayable(&good, &cur);
        assert!(r.replayable, "good recording refused: {}", r.reason);
        type Mutate = Box<dyn Fn(&mut RecordingFacts)>;
        let cases: Vec<(&str, Mutate)> = vec![
            ("not recorded", Box::new(|f| f.has_recording = false)),
            ("directory is missing", Box::new(|f| f.dir_exists = false)),
            ("header", Box::new(|f| f.header_ok = false)),
            ("no snapshots", Box::new(|f| f.snapshots = 0)),
            (
                "not recorded on current game version",
                Box::new(|f| f.commit = "deadbeef".into()),
            ),
            (
                "content differs",
                Box::new(|f| f.model_id_hash = "1".into()),
            ),
        ];
        for (want, mutate) in cases {
            let mut f = good.clone();
            mutate(&mut f);
            let r = check_replayable(&f, &cur);
            assert!(
                !r.replayable && r.reason.contains(want),
                "{want}: got {r:?}"
            );
        }
        assert!(
            !check_replayable(
                &good,
                &CurrentBuild {
                    commit: "41cef1ea".into(),
                    ..Default::default()
                }
            )
            .replayable
        );
        let mut mid = good.clone();
        mid.mid_run = true;
        let r = check_replayable(&mid, &cur);
        assert!(
            r.replayable && !r.reason.is_empty(),
            "mid-run recording: {r:?}"
        );
    }

    #[test]
    fn vdf_paths_read_as_the_go_regexp_did() {
        let vdf = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Program Files (x86)\\\\Steam\"\n\t}\n\t\"1\" { \"path\"  \"D:\\\\SteamLibrary\" }\n\t\"path\"\"x\"\n}";
        assert_eq!(
            vdf_paths(vdf),
            vec![r"C:\Program Files (x86)\Steam", r"D:\SteamLibrary"]
        );
    }
}
