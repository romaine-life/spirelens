//! The playlist files shared with the in-game replay player (docs/run-database.md
//! "Playlists", docs/replay-player.md). The JSON keys are a contract: snake_case, exactly as
//! below.

use std::fs;
use std::io::Write;
use std::time::Duration;

use crate::gojson::{self, Dec, Val, W};
use crate::gopath;
use crate::rundb::{not_exist, path_err};

/// format_version of playlist and play-now files.
pub const PLAYLIST_FORMAT_VERSION: i64 = 1;

/// The request file the game consumes (deletes).
pub const PLAY_NOW_FILE: &str = "play-now.json";

/// One entry of a playlist's runs list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaylistRun {
    pub game_start_time: i64,
    pub label: String,
}

impl PlaylistRun {
    pub fn write_fields(&self, w: &mut W, first: &mut bool) {
        w.key(first, "game_start_time");
        w.i64(self.game_start_time);
        w.key(first, "label");
        w.str(&self.label);
    }
}

pub fn write_runs(w: &mut W, runs: &[PlaylistRun]) {
    w.b.push(b'[');
    for (i, r) in runs.iter().enumerate() {
        if i > 0 {
            w.b.push(b',');
        }
        let mut f = true;
        w.b.push(b'{');
        r.write_fields(w, &mut f);
        w.b.push(b'}');
    }
    w.b.push(b']');
}

fn dec_runs(d: &mut Dec, v: &Val, runs: &mut Option<Vec<PlaylistRun>>) {
    d.slice(
        v,
        runs,
        "[]runweb.PlaylistRun",
        |d, v, r: &mut PlaylistRun| {
            d.object(
                v,
                "PlaylistRun",
                "runweb.PlaylistRun",
                &["game_start_time", "label"],
                |d, f, v| match f {
                    "game_start_time" => d.i64(v, &mut r.game_start_time, "int64"),
                    _ => d.string(v, &mut r.label),
                },
            )
        },
    );
}

/// <playlists>/<slug>.json.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Playlist {
    pub format_version: i64,
    pub name: String,
    pub created_at_utc: String,
    pub updated_at_utc: String,
    /// Informational; may be null. Empty is Go's nil RawMessage.
    pub filter: Vec<u8>,
    pub runs: Vec<PlaylistRun>,
}

impl Playlist {
    pub fn write_json(&self, w: &mut W) {
        let mut first = true;
        w.b.push(b'{');
        w.key(&mut first, "format_version");
        w.i64(self.format_version);
        w.key(&mut first, "name");
        w.str(&self.name);
        w.key(&mut first, "created_at_utc");
        w.str(&self.created_at_utc);
        w.key(&mut first, "updated_at_utc");
        w.str(&self.updated_at_utc);
        w.key(&mut first, "filter");
        if self.filter.is_empty() {
            w.null();
        } else {
            w.raw(&self.filter);
        }
        w.key(&mut first, "runs");
        write_runs(w, &self.runs);
        w.b.push(b'}');
    }
}

/// <playlists>/play-now.json: exactly one of playlist or runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayNow {
    pub format_version: i64,
    pub requested_at_utc: String,
    pub playlist: String,
    pub runs: Vec<PlaylistRun>,
}

impl PlayNow {
    pub fn write_json(&self, w: &mut W) {
        let mut first = true;
        w.b.push(b'{');
        w.key(&mut first, "format_version");
        w.i64(self.format_version);
        w.key(&mut first, "requested_at_utc");
        w.str(&self.requested_at_utc);
        if !self.playlist.is_empty() {
            w.key(&mut first, "playlist");
            w.str(&self.playlist);
        }
        if !self.runs.is_empty() {
            w.key(&mut first, "runs");
            write_runs(w, &self.runs);
        }
        w.b.push(b'}');
    }
}

fn utc_now() -> String {
    crate::gotime::now_utc()
}

/// Slugify turns a playlist name into its file stem: lower-case ASCII letters and digits,
/// other runs of characters collapsed to "-", at most 60 characters. "play-now" is reserved
/// for the request file.
pub fn slugify(name: &str) -> String {
    let mut b = String::new();
    let mut dash = false;
    for r in super::query::go_lower(name).chars() {
        if r.is_ascii_lowercase() || r.is_ascii_digit() {
            b.push(r);
            dash = false;
        } else if !b.is_empty() && !dash {
            b.push('-');
            dash = true;
        }
    }
    let mut s = b.trim_matches('-').to_string();
    if s.len() > 60 {
        s = s[..60].trim_matches('-').to_string();
    }
    if s.is_empty() {
        s = "playlist".to_string();
    }
    if s == PLAY_NOW_FILE.trim_end_matches(".json") {
        s.push_str("-list");
    }
    s
}

/// Guards path parameters: only what slugify can produce.
pub fn valid_slug(s: &str) -> bool {
    if s.is_empty() || s.len() > 64 || s == PLAY_NOW_FILE.trim_end_matches(".json") {
        return false;
    }
    s.chars()
        .all(|r| r.is_ascii_lowercase() || r.is_ascii_digit() || r == '-')
}

/// Writes JSON to `path` through a temp file in the same directory and a rename, so the
/// game never reads a half-written file. The temp name does not end in .json, so a reader
/// enumerating *.json never sees it. The rename is retried briefly in case the game has the
/// target open at that instant.
fn write_json_atomic(path: &str, compact: &[u8]) -> Result<(), String> {
    let mut b = gojson::indent(compact, "  ");
    b.push(b'\n');
    let dir = gopath::dir(path);
    crate::rundb::mkdir_all(&dir)?;
    let (tmp_name, mut tmp) = create_temp(&dir, &format!(".{}.*.tmp", gopath::base(path)))?;
    let fail = |e: String| {
        let _ = fs::remove_file(gopath::os_path(&tmp_name));
        e
    };
    if let Err(e) = tmp.write_all(&b) {
        drop(tmp);
        return Err(fail(path_err("write", &tmp_name, &e)));
    }
    if let Err(e) = tmp.sync_all() {
        drop(tmp);
        return Err(fail(path_err("sync", &tmp_name, &e)));
    }
    drop(tmp);
    let mut attempt = 0;
    loop {
        match fs::rename(gopath::os_path(&tmp_name), gopath::os_path(path)) {
            Ok(()) => return Ok(()),
            Err(e) if attempt >= 10 => {
                return Err(fail(format!(
                    "rename {tmp_name} {path}: {}",
                    crate::rundb::os_text(&e)
                )));
            }
            Err(_) => {}
        }
        attempt += 1;
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// os.CreateTemp: the pattern's `*` replaced by a random number, created exclusively.
fn create_temp(dir: &str, pattern: &str) -> Result<(String, fs::File), String> {
    let (prefix, suffix) = pattern.rsplit_once('*').unwrap_or((pattern, ""));
    let mut last = String::new();
    for _ in 0..10000 {
        let n: u32 = rand_u32();
        let name = gopath::join2(dir, &format!("{prefix}{n}{suffix}"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(gopath::os_path(&name))
        {
            Ok(f) => return Ok((name, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                last = path_err("open", &name, &e);
                break;
            }
        }
    }
    Err(last)
}

fn rand_u32() -> u32 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    h.finish() as u32
}

/// Reads and writes the playlists directory.
#[derive(Clone)]
pub struct PlaylistStore {
    pub dir: String,
}

/// A playlist plus its slug, or a file that failed to parse.
pub struct StoredPlaylist {
    pub slug: String,
    pub playlist: Option<Playlist>,
    pub error: String,
}

/// An error from the store, and whether it means the file isn't there (a 404).
#[derive(Debug)]
pub struct StoreErr {
    pub text: String,
    pub not_exist: bool,
}

impl From<String> for StoreErr {
    fn from(text: String) -> StoreErr {
        StoreErr {
            text,
            not_exist: false,
        }
    }
}

impl PlaylistStore {
    fn path(&self, slug: &str) -> String {
        gopath::join2(&self.dir, &format!("{slug}.json"))
    }

    /// Every <slug>.json except play-now.json, sorted by name.
    pub fn list(&self) -> Result<Vec<StoredPlaylist>, String> {
        let entries = match crate::rundb::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if not_exist(&e) => return Ok(Vec::new()),
            Err(e) => return Err(crate::rundb::read_dir_err(&self.dir, &e)),
        };
        let mut out = Vec::new();
        for e in entries {
            let name = &e.name;
            if e.is_dir
                || !name.ends_with(".json")
                || name == PLAY_NOW_FILE
                || name.starts_with('.')
            {
                continue;
            }
            let slug = name.strip_suffix(".json").unwrap_or(name).to_string();
            match self.get(&slug) {
                Ok(p) => out.push(StoredPlaylist {
                    slug,
                    playlist: Some(p),
                    error: String::new(),
                }),
                Err(err) => out.push(StoredPlaylist {
                    slug,
                    playlist: None,
                    error: err.text,
                }),
            }
        }
        out.sort_by(|a, b| {
            let key = |s: &StoredPlaylist| {
                s.playlist
                    .as_ref()
                    .map_or(s.slug.clone(), |p| super::query::go_lower(&p.name))
            };
            key(a).cmp(&key(b))
        });
        Ok(out)
    }

    /// Reads one playlist.
    pub fn get(&self, slug: &str) -> Result<Playlist, StoreErr> {
        if !valid_slug(slug) {
            return Err(format!("invalid playlist id {}", gojson::go_quote(slug)).into());
        }
        let path = self.path(slug);
        let b = fs::read(gopath::os_path(&path)).map_err(|e| StoreErr {
            text: path_err("open", &path, &e),
            not_exist: not_exist(&e),
        })?;
        let mut p = Playlist::default();
        let mut runs: Option<Vec<PlaylistRun>> = None;
        let res = gojson::parse(&b).and_then(|v| {
            let mut d = Dec::new(&b);
            const FIELDS: &[&str] = &[
                "format_version",
                "name",
                "created_at_utc",
                "updated_at_utc",
                "filter",
                "runs",
            ];
            d.object(
                &v,
                "Playlist",
                "runweb.Playlist",
                FIELDS,
                |d, f, v| match f {
                    "format_version" => d.i64(v, &mut p.format_version, "int"),
                    "name" => d.string(v, &mut p.name),
                    "created_at_utc" => d.string(v, &mut p.created_at_utc),
                    "updated_at_utc" => d.string(v, &mut p.updated_at_utc),
                    "filter" => p.filter = d.raw(v),
                    _ => dec_runs(d, v, &mut runs),
                },
            );
            d.finish()
        });
        if let Err(e) = res {
            return Err(format!("malformed playlist file: {e}").into());
        }
        p.runs = runs.unwrap_or_default();
        Ok(p)
    }

    /// base, or base-2, base-3... so it names no other existing playlist. `keep` is a slug
    /// that may be reused (the playlist being renamed).
    fn unique_slug(&self, base: &str, keep: &str) -> String {
        let mut slug = base.to_string();
        let mut n = 2;
        loop {
            if slug == keep {
                return slug;
            }
            if let Err(e) = fs::metadata(gopath::os_path(&self.path(&slug)))
                && not_exist(&e)
            {
                return slug;
            }
            let suffix = format!("-{n}");
            let mut trimmed = base.to_string();
            if trimmed.len() + suffix.len() > 64 {
                trimmed.truncate(64 - suffix.len());
            }
            slug = format!("{trimmed}{suffix}");
            n += 1;
        }
    }

    /// Writes a new playlist and returns its slug.
    pub fn create(
        &self,
        name: &str,
        runs: Vec<PlaylistRun>,
        filter: &[u8],
    ) -> Result<(String, Playlist), String> {
        let name = String::from_utf8_lossy(crate::rundb::trim_space(name.as_bytes())).into_owned();
        if name.is_empty() {
            return Err("playlist name is required".into());
        }
        let slug = self.unique_slug(&slugify(&name), "");
        let now = utc_now();
        let filter = if filter.is_empty() {
            b"null".to_vec()
        } else {
            filter.to_vec()
        };
        let p = Playlist {
            format_version: PLAYLIST_FORMAT_VERSION,
            name,
            created_at_utc: now.clone(),
            updated_at_utc: now,
            filter,
            runs,
        };
        let mut w = W::new(true);
        p.write_json(&mut w);
        write_json_atomic(&self.path(&slug), &w.b)?;
        Ok((slug, p))
    }

    /// Renames and/or replaces the run list of a playlist. A rename that changes the slug
    /// writes the new file first, then removes the old one. Returns the (possibly new) slug.
    pub fn update(
        &self,
        slug: &str,
        name: Option<&str>,
        runs: Option<Vec<PlaylistRun>>,
    ) -> Result<(String, Playlist), StoreErr> {
        let mut p = self.get(slug)?;
        let mut new_slug = slug.to_string();
        if let Some(n) = name {
            let n = String::from_utf8_lossy(crate::rundb::trim_space(n.as_bytes())).into_owned();
            if n.is_empty() {
                return Err("playlist name is required".to_string().into());
            }
            new_slug = self.unique_slug(&slugify(&n), slug);
            p.name = n;
        }
        if let Some(r) = runs {
            p.runs = r;
        }
        p.format_version = PLAYLIST_FORMAT_VERSION;
        p.updated_at_utc = utc_now();
        let mut w = W::new(true);
        p.write_json(&mut w);
        write_json_atomic(&self.path(&new_slug), &w.b)?;
        if new_slug != slug
            && let Err(e) = fs::remove_file(gopath::os_path(&self.path(slug)))
            && !not_exist(&e)
        {
            let text = format!(
                "renamed, but the old file could not be removed: {}",
                path_err("remove", &self.path(slug), &e)
            );
            return Err(text.into());
        }
        Ok((new_slug, p))
    }

    /// Removes a playlist file.
    pub fn delete(&self, slug: &str) -> Result<(), StoreErr> {
        if !valid_slug(slug) {
            return Err(format!("invalid playlist id {}", gojson::go_quote(slug)).into());
        }
        let path = self.path(slug);
        fs::remove_file(gopath::os_path(&path)).map_err(|e| StoreErr {
            text: path_err("remove", &path, &e),
            not_exist: not_exist(&e),
        })
    }

    /// Writes play-now.json for a saved playlist (slug) or an ad-hoc run list.
    pub fn request_play(&self, slug: &str, runs: Vec<PlaylistRun>) -> Result<PlayNow, String> {
        let mut req = PlayNow {
            format_version: PLAYLIST_FORMAT_VERSION,
            requested_at_utc: utc_now(),
            ..Default::default()
        };
        if !slug.is_empty() && !runs.is_empty() {
            return Err("give a playlist or runs, not both".into());
        } else if !slug.is_empty() {
            self.get(slug).map_err(|e| e.text)?;
            req.playlist = slug.to_string();
        } else if !runs.is_empty() {
            req.runs = runs;
        } else {
            return Err("nothing to play".into());
        }
        let mut w = W::new(true);
        req.write_json(&mut w);
        write_json_atomic(&gopath::join2(&self.dir, PLAY_NOW_FILE), &w.b)?;
        Ok(req)
    }

    /// The play-now request the game has not consumed yet, or None.
    pub fn pending_play(&self) -> Result<Option<PlayNow>, String> {
        let path = gopath::join2(&self.dir, PLAY_NOW_FILE);
        let b = match fs::read(gopath::os_path(&path)) {
            Ok(b) => b,
            Err(e) if not_exist(&e) => return Ok(None),
            Err(e) => return Err(path_err("open", &path, &e)),
        };
        let mut req = PlayNow::default();
        let mut runs: Option<Vec<PlaylistRun>> = None;
        let res = gojson::parse(&b).and_then(|v| {
            let mut d = Dec::new(&b);
            d.object(
                &v,
                "PlayNow",
                "runweb.PlayNow",
                &["format_version", "requested_at_utc", "playlist", "runs"],
                |d, f, v| match f {
                    "format_version" => d.i64(v, &mut req.format_version, "int"),
                    "requested_at_utc" => d.string(v, &mut req.requested_at_utc),
                    "playlist" => d.string(v, &mut req.playlist),
                    _ => dec_runs(d, v, &mut runs),
                },
            );
            d.finish()
        });
        if res.is_err() {
            return Ok(Some(PlayNow::default())); // present but unreadable: still pending from the page's view
        }
        req.runs = runs.unwrap_or_default();
        Ok(Some(req))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, PlaylistStore) {
        let d = tempfile::tempdir().unwrap();
        let s = PlaylistStore {
            dir: d.path().to_str().unwrap().to_string(),
        };
        (d, s)
    }

    #[test]
    fn slugify_and_valid_slug() {
        for (input, want) in [
            ("Regent wins", "regent-wins"),
            ("  A10 -- Ironclad!! ", "a10-ironclad"),
            ("D\u{e9}faites", "d-faites"),
            ("", "playlist"),
            ("!!!", "playlist"),
            ("play now", "play-now-list"),
        ] {
            assert_eq!(slugify(input), want, "{input:?}");
        }
        assert_eq!(slugify(&"a".repeat(80)), "a".repeat(60));
        for bad in ["", "play-now", "../x", "A", "a b", &"a".repeat(65)] {
            assert!(!valid_slug(bad), "valid_slug({bad:?})");
        }
    }

    #[test]
    fn playlist_file_contract_shape() {
        let (_d, store) = store();
        let (slug, _) = store
            .create(
                "Regent wins",
                vec![PlaylistRun {
                    game_start_time: 1792120868,
                    label: "2026-10-15 Regent A10 WIN f49".into(),
                }],
                br#"{"character":"CHARACTER.REGENT"}"#,
            )
            .unwrap();
        assert_eq!(slug, "regent-wins");
        let raw =
            fs::read_to_string(std::path::Path::new(&store.dir).join("regent-wins.json")).unwrap();
        let v = gojson::parse(raw.as_bytes()).unwrap();
        let gojson::Kind::Obj(m) = &v.kind else {
            panic!()
        };
        let mut keys: Vec<&str> = m.iter().map(|(k, _)| k.as_str()).collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "created_at_utc",
                "filter",
                "format_version",
                "name",
                "runs",
                "updated_at_utc"
            ]
        );
        assert!(raw.contains("\"format_version\": 1") && raw.contains("\"name\": \"Regent wins\""));
        assert!(
            raw.contains("\"game_start_time\": 1792120868")
                && raw.contains("\"label\": \"2026-10-15 Regent A10 WIN f49\"")
        );
        let created = m.iter().find(|(k, _)| k == "created_at_utc").unwrap();
        let gojson::Kind::Str(c) = &created.1.kind else {
            panic!()
        };
        assert!(
            chrono::NaiveDateTime::parse_from_str(c, "%Y-%m-%dT%H:%M:%SZ").is_ok(),
            "created_at_utc not UTC RFC 3339: {c}"
        );
        assert_eq!(
            fs::read_dir(&store.dir).unwrap().count(),
            1,
            "no temp file is left behind"
        );

        let (slug2, _) = store.create("Regent wins", Vec::new(), b"").unwrap();
        assert_eq!(slug2, "regent-wins-2");
        let raw2 =
            fs::read_to_string(std::path::Path::new(&store.dir).join(format!("{slug2}.json")))
                .unwrap();
        assert!(
            raw2.contains("\"filter\": null") && raw2.contains("\"runs\": []"),
            "empty playlist shape: {raw2}"
        );
    }

    #[test]
    fn playlist_rename_reorder_delete() {
        let (_d, store) = store();
        let run = |n: i64, l: &str| PlaylistRun {
            game_start_time: n,
            label: l.into(),
        };
        let (slug, _) = store
            .create("First", vec![run(1, "a"), run(2, "b"), run(3, "c")], b"")
            .unwrap();
        let reordered = vec![run(3, "c"), run(1, "a")];
        let (new_slug, p) = store
            .update(&slug, Some("Second name"), Some(reordered.clone()))
            .map_err(|e| e.text)
            .unwrap();
        assert_eq!(new_slug, "second-name");
        assert_eq!(p.name, "Second name");
        assert_eq!(p.runs, reordered);
        assert!(
            !std::path::Path::new(&store.dir).join("first.json").exists(),
            "old file kept after rename"
        );
        let list = store.list().unwrap();
        assert!(list.len() == 1 && list[0].slug == "second-name");
        store.delete("second-name").unwrap();
        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn play_now_contract_shape() {
        let (_d, store) = store();
        assert!(
            store.request_play("missing", Vec::new()).is_err(),
            "expected an error for an unknown playlist"
        );
        let (slug, _) = store
            .create(
                "Mine",
                vec![PlaylistRun {
                    game_start_time: 5,
                    label: "x".into(),
                }],
                b"",
            )
            .unwrap();
        store.request_play(&slug, Vec::new()).unwrap();
        let raw = fs::read_to_string(std::path::Path::new(&store.dir).join(PLAY_NOW_FILE)).unwrap();
        assert!(
            raw.contains("\"playlist\": \"mine\"") && !raw.contains("\"runs\""),
            "playlist request = {raw}"
        );
        store
            .request_play(
                "",
                vec![PlaylistRun {
                    game_start_time: 7,
                    label: "seven".into(),
                }],
            )
            .unwrap();
        let raw = fs::read_to_string(std::path::Path::new(&store.dir).join(PLAY_NOW_FILE)).unwrap();
        assert!(
            raw.contains("\"runs\"") && !raw.contains("\"playlist\""),
            "runs request = {raw}"
        );
        assert_eq!(
            store.list().unwrap().len(),
            1,
            "play-now.json listed as a playlist"
        );
        assert_eq!(store.pending_play().unwrap().unwrap().runs.len(), 1);
        fs::remove_file(std::path::Path::new(&store.dir).join(PLAY_NOW_FILE)).unwrap(); // the game consumes it
        assert!(store.pending_play().unwrap().is_none());
    }
}
