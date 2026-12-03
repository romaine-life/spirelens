//! The local web page of `spirelens-db serve`: filter runs in the run database and build
//! replay playlists the in-game replay player reads (docs/run-database.md "Run browser and
//! playlists").

pub mod build;
pub mod http;
pub mod playlists;
pub mod query;
pub mod sys;

use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};

use rusqlite::Connection;

use crate::cli::Exit;
use crate::goflag::FlagSet;
use crate::gojson::{self, Dec, W};
use crate::gopath;
use crate::gotime;
use crate::rundb::{self, backup, ingest};
use build::CurrentBuild;
use http::{Request, Response};
use playlists::{PlaylistRun, PlaylistStore};

const INDEX_HTML: &[u8] = include_bytes!("assets/index.html");

/// The ingest that ran before (or during) serving.
#[derive(Clone, Debug, Default)]
pub struct IngestStatus {
    /// ok | locked | failed | skipped
    pub state: String,
    pub message: String,
    pub at: String,
}

impl IngestStatus {
    fn write_json(&self, w: &mut W) {
        let mut first = true;
        w.b.push(b'{');
        w.key(&mut first, "state");
        w.str(&self.state);
        w.key(&mut first, "message");
        w.str(&self.message);
        w.key(&mut first, "at");
        w.str(&self.at);
        w.b.push(b'}');
    }
}

/// The page and its JSON API.
pub struct Server {
    pub db: Mutex<Connection>,
    /// Locates last-backup.json for the header's backup line.
    pub db_path: String,
    pub replays_dir: String,
    pub game_dir: String,
    pub playlists: PlaylistStore,
    /// Whether /api/ingest can run an ingest.
    pub can_ingest: bool,
    state: Mutex<(CurrentBuild, IngestStatus)>,
}

impl Server {
    /// Records the startup ingest and detects the current build.
    fn init(&self, db: &Connection, st: IngestStatus) {
        let build = build::detect_current_build(db, &self.game_dir);
        *self.state.lock().unwrap() = (build, st);
    }

    fn current(&self) -> (CurrentBuild, IngestStatus) {
        self.state.lock().unwrap().clone()
    }

    /// One incremental ingest, respecting the ingest lock.
    fn ingest(&self, db: &Connection) -> IngestStatus {
        run_ingest(db, &self.db_path, &self.replays_dir)
    }
}

fn run_ingest(db: &Connection, db_path: &str, replays: &str) -> IngestStatus {
    let now = gotime::now_local_rfc3339();
    let lock = match rundb::acquire_ingest_lock(db_path) {
        Err(e) => {
            return IngestStatus {
                state: "failed".into(),
                message: e,
                at: now,
            };
        }
        Ok(None) => {
            return IngestStatus {
                state: "locked".into(),
                message: "another ingest is running; serving the data as it is".into(),
                at: now,
            };
        }
        Ok(Some(l)) => l,
    };
    let mut warnings = 0;
    let opts = ingest::IngestOptions {
        replays_dir: replays.to_string(),
        history_dirs: rundb::default_history_dirs(),
        spirelens_runs_dir: rundb::default_spirelens_runs_dir(),
        force: false,
    };
    let result = ingest::ingest(db, &opts, &mut |_| warnings += 1);
    drop(lock);
    match result {
        Err(e) => IngestStatus {
            state: "failed".into(),
            message: e.0,
            at: now,
        },
        Ok(r) => {
            let n = r.recordings.ingested + r.history.ingested + r.spirelens.ingested;
            IngestStatus {
                state: "ok".into(),
                message: format!("{n} new or changed sources, {warnings} warnings"),
                at: gotime::now_local_rfc3339(),
            }
        }
    }
}

/// net.SplitHostPort's checks, with Go's error text.
fn split_host_port(hostport: &str) -> Result<(String, String), String> {
    let err = |why: &str| Err(format!("address {hostport}: {why}"));
    let Some(i) = hostport.rfind(':') else {
        return err("missing port in address");
    };
    let (host, port);
    if hostport.starts_with('[') {
        let Some(end) = hostport.find(']') else {
            return err("missing ']' in address");
        };
        match end + 1 {
            n if n == hostport.len() => return err("missing port in address"),
            n if n == i => {}
            n if hostport.as_bytes()[n] == b':' => return err("too many colons in address"),
            _ => return err("missing port in address"),
        }
        host = hostport[1..end].to_string();
        if host.contains('[') || hostport[end + 1..].contains(['[', ']']) {
            return err("unexpected '[' in address");
        }
    } else {
        host = hostport[..i].to_string();
        if host.contains(':') {
            return err("too many colons in address");
        }
        if host.contains('[') {
            return err("unexpected '[' in address");
        }
        if host.contains(']') {
            return err("unexpected ']' in address");
        }
    }
    port = hostport[i + 1..].to_string();
    Ok((host, port))
}

/// net.ParseIP for the forms Go accepts.
fn parse_ip(s: &str) -> Option<IpAddr> {
    s.parse::<IpAddr>().ok()
}

fn is_loopback(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_loopback(),
        IpAddr::V6(v) => v.is_loopback() || v.to_ipv4_mapped().is_some_and(|m| m.is_loopback()),
    }
}

/// Requests must name a loopback Host (blocks DNS-rebinding pages).
pub fn loopback_host(hostport: &str) -> bool {
    let mut host = hostport.to_string();
    if let Ok((h, _)) = split_host_port(hostport) {
        host = h;
    }
    let host = host.trim_matches(['[', ']']);
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    parse_ip(host).is_some_and(|ip| is_loopback(&ip))
}

pub fn run_serve(args: &[String]) -> Result<(), Exit> {
    let mut fs = FlagSet::new("serve");
    fs.string("addr", "127.0.0.1:8737", "listen address (loopback only)");
    fs.string("db", &rundb::default_db_path(), "database file");
    fs.string(
        "replays",
        &rundb::default_replays_dir(),
        "SpireLens replays directory",
    );
    fs.string(
        "playlists",
        &rundb::default_playlists_dir(),
        "playlists directory shared with the game",
    );
    fs.string(
        "game-dir",
        "",
        "Slay the Spire 2 install directory (default: found through Steam)",
    );
    fs.boolean("no-ingest", "do not ingest before serving");
    let v = fs.parse(args).map_err(Exit::Code)?;
    let addr = v.str("addr");
    let (host, port) = split_host_port(&addr)
        .map_err(|e| Exit::Fail(format!("--addr {}: {e}", gojson::go_quote(&addr))))?;
    if host != "localhost" && !parse_ip(&host).is_some_and(|ip| is_loopback(&ip)) {
        return Err(Exit::Fail(format!(
            "--addr {}: serve binds to a loopback address only (127.0.0.1, ::1 or localhost)",
            gojson::go_quote(&addr)
        )));
    }
    let db_path = v.str("db");
    let playlists_dir = v.str("playlists");
    rundb::mkdir_all(&gopath::dir(&db_path))?;
    rundb::mkdir_all(&playlists_dir)?;
    let db = rundb::open(&db_path)?;
    let server = Arc::new(Server {
        db: Mutex::new(db),
        db_path: db_path.clone(),
        replays_dir: v.str("replays"),
        game_dir: v.str("game-dir"),
        playlists: PlaylistStore { dir: playlists_dir },
        can_ingest: true,
        state: Mutex::new(Default::default()),
    });
    let mut status = IngestStatus {
        state: "skipped".into(),
        message: "ingest skipped (--no-ingest)".into(),
        at: gotime::now_local_rfc3339(),
    };
    {
        let db = server.db.lock().unwrap();
        if !v.bool("no-ingest") {
            println!("ingesting…");
            let _ = std::io::stdout().flush();
            status = server.ingest(&db);
            println!("ingest: {} ({})", status.state, status.message);
        }
        server.init(&db, status);
    }

    let ip: IpAddr = if host == "localhost" {
        IpAddr::from([127, 0, 0, 1])
    } else {
        parse_ip(&host).unwrap()
    };
    let port_n: u16 = port
        .parse()
        .map_err(|_| Exit::Fail(format!("listen tcp: lookup port {port}: unknown port")))?;
    let listener = TcpListener::bind(SocketAddr::new(ip, port_n))
        .map_err(|e| Exit::Fail(format!("listen tcp {addr}: bind: {}", rundb::os_text(&e))))?;
    let local = listener
        .local_addr()
        .map_err(|e| Exit::Fail(rundb::os_text(&e)))?;
    println!("serving http://{local}/  (Ctrl+C to stop)");
    let _ = std::io::stdout().flush();
    sys::on_interrupt(local);
    for conn in listener.incoming() {
        if sys::interrupted() {
            break;
        }
        let Ok(stream) = conn else { continue };
        let server = Arc::clone(&server);
        std::thread::spawn(move || serve_conn(&server, stream));
    }
    Ok(())
}

fn serve_conn(server: &Server, stream: TcpStream) {
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_half);
    let mut stream = stream;
    while let Some(req) = http::read_request(&mut reader, 1 << 20) {
        let close = req
            .header("Connection")
            .is_some_and(|c| c.eq_ignore_ascii_case("close"));
        match handle(server, &req) {
            Reply::Full(r) => {
                if http::write_response(&mut stream, &req.method, &r, close).is_err() || close {
                    return;
                }
            }
            Reply::Events(headers) => {
                play_events(server, &mut stream, headers);
                return;
            }
        }
    }
}

enum Reply {
    Full(Response),
    /// The play-status event stream, with the headers set so far.
    Events(Vec<(String, String)>),
}

fn json_response(
    status: u16,
    mut headers: Vec<(String, String)>,
    write: impl FnOnce(&mut W),
) -> Reply {
    let mut w = W::new(false);
    write(&mut w);
    w.b.push(b'\n');
    let mut r = Response::new(status);
    r.headers.append(&mut headers);
    r.set("Content-Type", "application/json; charset=utf-8");
    r.body = w.b;
    Reply::Full(r)
}

fn error_json(status: u16, headers: Vec<(String, String)>, msg: &str) -> Reply {
    json_response(status, headers, |w| {
        let mut f = true;
        w.b.push(b'{');
        w.key(&mut f, "error");
        w.str(msg);
        w.b.push(b'}');
    })
}

/// What a mux pattern is: its method and path (`{slug}` one segment, "/" every path).
const ROUTES: &[(&str, &str)] = &[
    ("GET", "/"),
    ("GET", "/api/meta"),
    ("POST", "/api/runs"),
    ("POST", "/api/ingest"),
    ("GET", "/api/playlists"),
    ("POST", "/api/playlists"),
    ("PUT", "/api/playlists/{slug}"),
    ("DELETE", "/api/playlists/{slug}"),
    ("GET", "/api/play"),
    ("GET", "/api/play/events"),
    ("POST", "/api/play"),
];

/// How specifically a pattern's path matches a request path (higher is more specific), and
/// its wildcard's value.
fn path_match(pattern: &str, raw_path: &str) -> Option<(u8, Option<String>)> {
    if pattern == "/" {
        return Some((0, None));
    }
    if let Some(prefix) = pattern.strip_suffix("{slug}") {
        let rest = raw_path.strip_prefix(prefix)?;
        if rest.is_empty() || rest.contains('/') {
            return None;
        }
        return Some((
            1,
            Some(http::unescape(rest).unwrap_or_else(|| rest.to_string())),
        ));
    }
    (pattern == raw_path).then_some((2, None))
}

fn handle(server: &Server, req: &Request) -> Reply {
    if !loopback_host(&req.host) {
        return Reply::Full(Response::error(
            "spirelens-db serve answers only on localhost",
            403,
        ));
    }
    if req.method != "GET"
        && req.method != "HEAD"
        && req.header("X-SpireLens").is_none_or(str::is_empty)
    {
        return Reply::Full(Response::error("missing X-SpireLens header", 403));
    }
    let base = vec![
        ("Cache-Control".to_string(), "no-store".to_string()),
        ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
    ];
    let with_base = |mut r: Response| {
        let mut h = base.clone();
        for (k, v) in r.headers.drain(..) {
            if let Some(e) = h.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(&k)) {
                e.1 = v;
            } else {
                h.push((k, v));
            }
        }
        r.headers = h;
        Reply::Full(r)
    };

    // Go's mux redirects a path that isn't clean to its clean form.
    let cleaned = http::clean_path(&req.raw_path);
    if cleaned != req.raw_path && req.method != "CONNECT" {
        let mut target = cleaned;
        if !req.query.is_empty() {
            target = format!("{target}?{}", req.query);
        }
        return with_base(redirect(&req.method, &target));
    }

    let method = if req.method == "HEAD" {
        "GET"
    } else {
        req.method.as_str()
    };
    let mut best: Option<(u8, usize, Option<String>)> = None;
    for (i, (m, p)) in ROUTES.iter().enumerate() {
        if *m != method {
            continue;
        }
        if let Some((score, slug)) = path_match(p, &req.raw_path)
            && best.as_ref().is_none_or(|b| score > b.0)
        {
            best = Some((score, i, slug));
        }
    }
    let Some((_, route, slug)) = best else {
        let mut methods: Vec<&str> = ROUTES
            .iter()
            .filter(|(_, p)| path_match(p, &req.raw_path).is_some())
            .map(|(m, _)| *m)
            .collect();
        if methods.contains(&"GET") {
            methods.push("HEAD");
        }
        methods.sort();
        methods.dedup();
        if methods.is_empty() {
            return with_base(Response::error("404 page not found", 404));
        }
        let mut r = Response::error("Method Not Allowed", 405);
        r.set("Allow", &methods.join(", "));
        return with_base(r);
    };
    let reply = match ROUTES[route] {
        ("GET", "/") => {
            let r = file_server(req);
            let missing = r.status == 404;
            let mut reply = with_base(r);
            // Go's file server drops a Cache-Control header set before it answers an error.
            if missing && let Reply::Full(r) = &mut reply {
                r.headers
                    .retain(|(k, _)| !k.eq_ignore_ascii_case("Cache-Control"));
            }
            return reply;
        }
        ("GET", "/api/meta") => handle_meta(server),
        ("POST", "/api/runs") => handle_runs(server, req),
        ("POST", "/api/ingest") => handle_ingest(server),
        ("GET", "/api/playlists") => handle_list_playlists(server),
        ("POST", "/api/playlists") => handle_create_playlist(server, req),
        ("PUT", _) => handle_update_playlist(server, req, &slug.unwrap_or_default()),
        ("DELETE", _) => handle_delete_playlist(server, &slug.unwrap_or_default()),
        ("GET", "/api/play") => handle_play_status(server),
        ("GET", "/api/play/events") => return Reply::Events(base),
        _ => handle_play(server, req),
    };
    match reply {
        Reply::Full(r) => with_base(r),
        other => other,
    }
}

/// The mux's redirect to a cleaned path: http.Redirect with 307, Location, and for GET and
/// HEAD an HTML content type, with a short note as the body of a GET.
fn redirect(method: &str, target: &str) -> Response {
    let mut r = Response::new(307);
    r.set("Location", target);
    if method == "GET" || method == "HEAD" {
        r.set("Content-Type", "text/html; charset=utf-8");
    }
    if method == "GET" {
        r.body = format!(
            "<a href=\"{}\">Temporary Redirect</a>.\n\n",
            html_escape(target)
        )
        .into_bytes();
    }
    r
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&#34;")
        .replace('\'', "&#39;")
}

/// http.FileServerFS over the page's one file: "/" is index.html, "/index.html" redirects to
/// "./", anything else is not found.
fn file_server(req: &Request) -> Response {
    if req.path.ends_with("/index.html") {
        let mut r = Response::new(301);
        let mut loc = "./".to_string();
        if !req.query.is_empty() {
            loc = format!("{loc}?{}", req.query);
        }
        r.set("Location", &loc);
        return r;
    }
    let name = http::path_clean(if req.path.starts_with('/') {
        &req.path
    } else {
        "/"
    });
    if name != "/" {
        return Response::error("404 page not found", 404);
    }
    if !req.path.ends_with('/') {
        let mut r = Response::new(301);
        r.set("Location", "/");
        return r;
    }
    let mut r = Response::new(200);
    r.set("Accept-Ranges", "bytes");
    r.set("Content-Type", "text/html; charset=utf-8");
    r.body = INDEX_HTML.to_vec();
    r
}

/// readJSON: the body's first JSON value (at most 1 MiB of it), decoded by `dec`.
fn read_json(req: &Request, dec: impl FnOnce(&mut Dec, &gojson::Val)) -> Result<(), String> {
    let limit = req.body.len().min(1 << 20);
    let body = &req.body[..limit];
    let value = match gojson::first_value(body) {
        Ok(v) => v,
        Err(e) if e == "unexpected EOF" && req.body_too_large => {
            return Err("bad request body: http: request body too large".into());
        }
        Err(e) => return Err(format!("bad request body: {e}")),
    };
    let v = gojson::parse(value).map_err(|e| format!("bad request body: {e}"))?;
    let mut d = Dec::new(value);
    dec(&mut d, &v);
    d.finish().map_err(|e| format!("bad request body: {e}"))
}

fn handle_meta(server: &Server) -> Reply {
    let db = server.db.lock().unwrap();
    let meta = match query::load_meta(&db) {
        Ok(m) => m,
        Err(e) => return error_json(500, Vec::new(), &e.0),
    };
    drop(db);
    let (build, ingest) = server.current();
    let backup = if server.db_path.is_empty() {
        None
    } else {
        backup::load_backup_state(&server.db_path)
    };
    json_response(200, Vec::new(), |w| {
        let mut f = true;
        w.b.push(b'{');
        w.key(&mut f, "backup");
        match &backup {
            Some(b) => b.write_json(w),
            None => w.null(),
        }
        w.key(&mut f, "build");
        build.write_json(w);
        w.key(&mut f, "ingest");
        ingest.write_json(w);
        w.key(&mut f, "meta");
        meta.write_json(w);
        w.key(&mut f, "playlists_dir");
        w.str(&server.playlists.dir);
        w.b.push(b'}');
    })
}

fn write_rows(w: &mut W, rows: &[query::RunRow]) {
    w.b.push(b'[');
    for (i, r) in rows.iter().enumerate() {
        if i > 0 {
            w.b.push(b',');
        }
        r.write_json(w);
    }
    w.b.push(b']');
}

fn handle_runs(server: &Server, req: &Request) -> Reply {
    let mut f = query::Filter::default();
    if let Err(e) = read_json(req, |d, v| query::dec_filter(d, v, &mut f)) {
        return error_json(400, Vec::new(), &e);
    }
    let (build, _) = server.current();
    let db = server.db.lock().unwrap();
    match query::query_runs(&db, &f, &build, &server.replays_dir) {
        Err(e) => error_json(500, Vec::new(), &e.0),
        Ok(rows) => json_response(200, Vec::new(), |w| {
            let mut first = true;
            w.b.push(b'{');
            w.key(&mut first, "runs");
            write_rows(w, &rows);
            w.b.push(b'}');
        }),
    }
}

fn handle_ingest(server: &Server) -> Reply {
    let db = server.db.lock().unwrap();
    let st = if server.can_ingest {
        server.ingest(&db)
    } else {
        IngestStatus {
            state: "skipped".into(),
            message: "ingest is not available".into(),
            at: gotime::now_local_rfc3339(),
        }
    };
    server.init(&db, st);
    drop(db);
    let (build, ingest) = server.current();
    json_response(200, Vec::new(), |w| {
        let mut f = true;
        w.b.push(b'{');
        w.key(&mut f, "build");
        build.write_json(w);
        w.key(&mut f, "ingest");
        ingest.write_json(w);
        w.b.push(b'}');
    })
}

fn handle_list_playlists(server: &Server) -> Reply {
    let stored = match server.playlists.list() {
        Ok(s) => s,
        Err(e) => return error_json(500, Vec::new(), &e),
    };
    let (build, _) = server.current();
    let all = {
        let db = server.db.lock().unwrap();
        match query::query_runs(&db, &query::Filter::default(), &build, &server.replays_dir) {
            Ok(a) => a,
            Err(e) => return error_json(500, Vec::new(), &e.0),
        }
    };
    let by_id: HashMap<i64, &query::RunRow> = all.iter().map(|r| (r.game_start_time, r)).collect();
    json_response(200, Vec::new(), |w| {
        let mut f = true;
        w.b.push(b'{');
        w.key(&mut f, "playlists");
        w.b.push(b'[');
        for (i, sp) in stored.iter().enumerate() {
            if i > 0 {
                w.b.push(b',');
            }
            let mut g = true;
            w.b.push(b'{');
            w.key(&mut g, "slug");
            w.str(&sp.slug);
            if let Some(p) = &sp.playlist {
                if !p.name.is_empty() {
                    w.key(&mut g, "name");
                    w.str(&p.name);
                }
                if !p.created_at_utc.is_empty() {
                    w.key(&mut g, "created_at_utc");
                    w.str(&p.created_at_utc);
                }
                if !p.updated_at_utc.is_empty() {
                    w.key(&mut g, "updated_at_utc");
                    w.str(&p.updated_at_utc);
                }
                if !p.filter.is_empty() {
                    w.key(&mut g, "filter");
                    w.raw(&p.filter);
                }
            }
            w.key(&mut g, "runs");
            w.b.push(b'[');
            for (j, pr) in sp.playlist.iter().flat_map(|p| p.runs.iter()).enumerate() {
                if j > 0 {
                    w.b.push(b',');
                }
                let mut h = true;
                w.b.push(b'{');
                pr.write_fields(w, &mut h);
                let (replay, known) = match by_id.get(&pr.game_start_time) {
                    Some(row) => (row.replay.clone(), true),
                    None => (
                        build::Replayability {
                            replayable: false,
                            reason: "not in the run database".into(),
                        },
                        false,
                    ),
                };
                replay.write_fields(w, &mut h);
                w.key(&mut h, "known");
                w.boolean(known);
                w.b.push(b'}');
            }
            w.b.push(b']');
            if !sp.error.is_empty() {
                w.key(&mut g, "error");
                w.str(&sp.error);
            }
            w.b.push(b'}');
        }
        w.b.push(b']');
        w.b.push(b'}');
    })
}

/// playlistBody: name, runs and filter as the page sends them.
#[derive(Default)]
struct PlaylistBody {
    name: Option<String>,
    runs: Option<Vec<i64>>,
    filter: Vec<u8>,
}

fn dec_playlist_body(d: &mut Dec, v: &gojson::Val, b: &mut PlaylistBody) {
    d.object(
        v,
        "playlistBody",
        "runweb.playlistBody",
        &["name", "runs", "filter"],
        |d, f, v| match f {
            "name" => d.opt_string(v, &mut b.name),
            "runs" => d.slice(v, &mut b.runs, "[]int64", |d, v, n: &mut i64| {
                d.i64(v, n, "int64")
            }),
            _ => b.filter = d.raw(v),
        },
    );
}

fn nonnil(w: &mut W, v: &[i64]) {
    w.b.push(b'[');
    for (i, n) in v.iter().enumerate() {
        if i > 0 {
            w.b.push(b',');
        }
        w.i64(*n);
    }
    w.b.push(b']');
}

fn slug_reply(slug: &str, p: &playlists::Playlist, dropped: &[i64]) -> Reply {
    json_response(200, Vec::new(), |w| {
        let mut f = true;
        w.b.push(b'{');
        w.key(&mut f, "dropped");
        nonnil(w, dropped);
        w.key(&mut f, "playlist");
        p.write_json(w);
        w.key(&mut f, "slug");
        w.str(slug);
        w.b.push(b'}');
    })
}

fn handle_create_playlist(server: &Server, req: &Request) -> Reply {
    let mut body = PlaylistBody::default();
    if let Err(e) = read_json(req, |d, v| dec_playlist_body(d, v, &mut body)) {
        return error_json(400, Vec::new(), &e);
    }
    let Some(name) = body.name else {
        return error_json(400, Vec::new(), "playlist name is required");
    };
    let (runs, dropped) = {
        let db = server.db.lock().unwrap();
        match query::lookup_runs(
            &db,
            body.runs.as_deref().unwrap_or(&[]),
            &server.replays_dir,
            &HashMap::new(),
        ) {
            Ok(r) => r,
            Err(e) => return error_json(500, Vec::new(), &e.0),
        }
    };
    match server.playlists.create(&name, runs, &body.filter) {
        Err(e) => error_json(400, Vec::new(), &e),
        Ok((slug, p)) => slug_reply(&slug, &p, &dropped),
    }
}

fn handle_update_playlist(server: &Server, req: &Request, slug: &str) -> Reply {
    if !playlists::valid_slug(slug) {
        return error_json(
            400,
            Vec::new(),
            &format!("invalid playlist id {}", gojson::go_quote(slug)),
        );
    }
    let mut body = PlaylistBody::default();
    if let Err(e) = read_json(req, |d, v| dec_playlist_body(d, v, &mut body)) {
        return error_json(400, Vec::new(), &e);
    }
    let mut runs: Option<Vec<PlaylistRun>> = None;
    let mut dropped: Vec<i64> = Vec::new();
    if let Some(ids) = &body.runs {
        // A run the database does not know keeps its stored label.
        let mut keep = HashMap::new();
        if let Ok(old) = server.playlists.get(slug) {
            for pr in old.runs {
                keep.insert(pr.game_start_time, pr.label);
            }
        }
        let db = server.db.lock().unwrap();
        match query::lookup_runs(&db, ids, &server.replays_dir, &keep) {
            Ok((r, d)) => {
                runs = Some(r);
                dropped = d;
            }
            Err(e) => return error_json(500, Vec::new(), &e.0),
        }
    }
    match server.playlists.update(slug, body.name.as_deref(), runs) {
        Ok((new_slug, p)) => slug_reply(&new_slug, &p, &dropped),
        Err(e) => error_json(if e.not_exist { 404 } else { 400 }, Vec::new(), &e.text),
    }
}

fn handle_delete_playlist(server: &Server, slug: &str) -> Reply {
    match server.playlists.delete(slug) {
        Err(e) => error_json(if e.not_exist { 404 } else { 400 }, Vec::new(), &e.text),
        Ok(()) => json_response(200, Vec::new(), |w| {
            let mut f = true;
            w.b.push(b'{');
            w.key(&mut f, "deleted");
            w.boolean(true);
            w.b.push(b'}');
        }),
    }
}

#[derive(Default)]
struct PlayBody {
    playlist: String,
    runs: Option<Vec<i64>>,
}

fn handle_play(server: &Server, req: &Request) -> Reply {
    let mut body = PlayBody::default();
    let res = read_json(req, |d, v| {
        d.object(
            v,
            "playBody",
            "runweb.playBody",
            &["playlist", "runs"],
            |d, f, v| match f {
                "playlist" => d.string(v, &mut body.playlist),
                _ => d.slice(v, &mut body.runs, "[]int64", |d, v, n: &mut i64| {
                    d.i64(v, n, "int64")
                }),
            },
        )
    });
    if let Err(e) = res {
        return error_json(400, Vec::new(), &e);
    }
    let mut runs = Vec::new();
    let mut dropped = Vec::new();
    let ids = body.runs.unwrap_or_default();
    if !ids.is_empty() {
        let db = server.db.lock().unwrap();
        match query::lookup_runs(&db, &ids, &server.replays_dir, &HashMap::new()) {
            Ok((r, d)) => {
                runs = r;
                dropped = d;
            }
            Err(e) => return error_json(500, Vec::new(), &e.0),
        }
        if runs.is_empty() {
            return error_json(400, Vec::new(), "none of those runs has a recording");
        }
    }
    match server.playlists.request_play(&body.playlist, runs) {
        Err(e) => error_json(400, Vec::new(), &e),
        Ok(r) => json_response(200, Vec::new(), |w| {
            let mut f = true;
            w.b.push(b'{');
            w.key(&mut f, "dropped");
            nonnil(w, &dropped);
            w.key(&mut f, "request");
            r.write_json(w);
            w.b.push(b'}');
        }),
    }
}

/// {"pending":…,"request":…}, or the error that kept the request from being read.
fn play_payload(server: &Server, html: bool) -> Result<Vec<u8>, (String, Vec<u8>)> {
    let mut w = W::new(html);
    match server.playlists.pending_play() {
        Ok(req) => {
            let mut f = true;
            w.b.push(b'{');
            w.key(&mut f, "pending");
            w.boolean(req.is_some());
            w.key(&mut f, "request");
            match &req {
                Some(r) => r.write_json(&mut w),
                None => w.null(),
            }
            w.b.push(b'}');
            Ok(w.b)
        }
        Err(e) => {
            let mut f = true;
            w.b.push(b'{');
            w.key(&mut f, "error");
            w.str(&e);
            w.key(&mut f, "pending");
            w.boolean(true);
            w.b.push(b'}');
            Err((e, w.b))
        }
    }
}

fn handle_play_status(server: &Server) -> Reply {
    match play_payload(server, false) {
        Ok(mut b) => {
            b.push(b'\n');
            let mut r = Response::new(200);
            r.set("Content-Type", "application/json; charset=utf-8");
            r.body = b;
            Reply::Full(r)
        }
        Err((e, _)) => error_json(500, Vec::new(), &e),
    }
}

/// Streams the play-now request's state as server-sent events: one event when the stream
/// opens, then one each time the request appears, changes or is consumed by the game. The
/// playlists directory is watched, so the page never asks again.
fn play_events(server: &Server, stream: &mut TcpStream, mut headers: Vec<(String, String)>) {
    headers.push(("Content-Type".into(), "text/event-stream".into()));
    if http::write_stream_head(stream, &headers).is_err() {
        return;
    }
    // (a change is waiting, the stream is over)
    let signal = Arc::new((Mutex::new((false, false)), Condvar::new()));
    let stop = sys::Stop::new();

    let watcher = {
        let signal = Arc::clone(&signal);
        let stop = stop.clone();
        let dir = server.playlists.dir.clone();
        std::thread::spawn(move || {
            let res = sys::watch_dir(&dir, &stop, || {
                let (m, cv) = &*signal;
                m.lock().unwrap().0 = true; // one queued re-read covers a burst
                cv.notify_one();
            });
            let over = signal.0.lock().unwrap().1;
            if let Err(e) = res
                && !over
            {
                let _ = writeln!(std::io::stderr(), "play-status stream: {e}");
            }
        })
    };
    if let Ok(mut probe) = stream.try_clone() {
        let signal = Arc::clone(&signal);
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            while let Ok(n) = probe.read(&mut buf) {
                if n == 0 {
                    break;
                }
            }
            let (m, cv) = &*signal;
            m.lock().unwrap().1 = true;
            cv.notify_one();
            stop.stop();
        });
    }

    let mut last: Vec<u8> = Vec::new();
    let mut send = |stream: &mut TcpStream| -> bool {
        let b = match play_payload(server, true) {
            Ok(b) => b,
            Err((_, b)) => b,
        };
        if b == last {
            return true;
        }
        last = b.clone();
        let mut ev = b"data: ".to_vec();
        ev.extend_from_slice(&b);
        ev.extend_from_slice(b"\n\n");
        http::write_chunk(stream, &ev).is_ok()
    };
    if send(stream) {
        loop {
            let (m, cv) = &*signal;
            let mut g = m.lock().unwrap();
            while !g.0 && !g.1 {
                g = cv.wait(g).unwrap();
            }
            if g.1 {
                break;
            }
            g.0 = false;
            drop(g);
            if !send(stream) {
                break;
            }
        }
    }
    signal.0.lock().unwrap().1 = true;
    stop.stop();
    let _ = stream.shutdown(std::net::Shutdown::Both);
    let _ = watcher.join();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_hosts() {
        for h in [
            "127.0.0.1:8737",
            "localhost:8737",
            "[::1]:8737",
            "LOCALHOST",
        ] {
            assert!(loopback_host(h), "{h} rejected");
        }
        for h in ["evil.example:8737", "192.168.1.5:8737", ""] {
            assert!(!loopback_host(h), "{h} accepted");
        }
    }

    #[test]
    fn split_host_port_matches_go() {
        assert_eq!(
            split_host_port("127.0.0.1:8737"),
            Ok(("127.0.0.1".into(), "8737".into()))
        );
        assert_eq!(split_host_port("[::1]:80"), Ok(("::1".into(), "80".into())));
        assert_eq!(
            split_host_port("abc").unwrap_err(),
            "address abc: missing port in address"
        );
        assert_eq!(
            split_host_port("a:b:c").unwrap_err(),
            "address a:b:c: too many colons in address"
        );
    }

    #[test]
    fn routes_pick_the_most_specific_pattern() {
        assert_eq!(
            path_match("/api/playlists/{slug}", "/api/playlists/abc"),
            Some((1, Some("abc".into())))
        );
        assert_eq!(
            path_match("/api/playlists/{slug}", "/api/playlists/a/b"),
            None
        );
        assert_eq!(path_match("/api/playlists/{slug}", "/api/playlists/"), None);
        assert_eq!(path_match("/", "/anything"), Some((0, None)));
    }
}
