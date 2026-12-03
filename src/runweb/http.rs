//! A small HTTP/1.1 server for the loopback page: requests read with their bodies,
//! keep-alive, and the parts of Go's net/http the page's answers depend on (Go's path
//! cleaning redirect, its 404 and 405 answers, http.Error's text).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

pub struct Request {
    pub method: String,
    /// The path as sent (escaped).
    pub raw_path: String,
    /// The unescaped path (Go's r.URL.Path).
    pub path: String,
    pub query: String,
    pub host: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The body exceeded what was read of it (Content-Length past the limit).
    pub body_too_large: bool,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn new(status: u16) -> Response {
        Response {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn set(&mut self, k: &str, v: &str) {
        if let Some(h) = self
            .headers
            .iter_mut()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
        {
            h.1 = v.to_string();
        } else {
            self.headers.push((k.to_string(), v.to_string()));
        }
    }

    /// http.Error: the text and a newline, as plain text that must not be sniffed.
    pub fn error(text: &str, status: u16) -> Response {
        let mut r = Response::new(status);
        r.set("Content-Type", "text/plain; charset=utf-8");
        r.set("X-Content-Type-Options", "nosniff");
        r.body = format!("{text}\n").into_bytes();
        r
    }
}

pub fn status_text(code: u16) -> &'static str {
    match code {
        200 => "OK",
        301 => "Moved Permanently",
        307 => "Temporary Redirect",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Request Entity Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        _ => "",
    }
}

/// Percent-decoding of a path (Go's PathUnescape); None for a bad escape.
pub fn unescape(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            if !h.bytes().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// Go's cleanPath for the mux: path.Clean, keeping a trailing slash.
pub fn clean_path(p: &str) -> String {
    if p.is_empty() {
        return "/".to_string();
    }
    let p = if p.starts_with('/') {
        p.to_string()
    } else {
        format!("/{p}")
    };
    let mut np = path_clean(&p);
    if p.ends_with('/') && np != "/" {
        np.push('/');
    }
    np
}

/// path.Clean (slash-separated).
pub fn path_clean(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let rooted = p.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !rooted {
                    parts.push("..");
                }
            }
            s => parts.push(s),
        }
    }
    let joined = parts.join("/");
    if rooted {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

/// Reads one request; None when the connection closed or sent something unreadable.
pub fn read_request(reader: &mut BufReader<TcpStream>, max_body: usize) -> Option<Request> {
    let _ = reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(10)));
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if !line.trim().is_empty() {
            break;
        }
    }
    let mut parts = line.trim_end().splitn(3, ' ');
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let _version = parts.next()?;
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).ok()? == 0 {
            return None;
        }
        let h = h.trim_end_matches(['\r', '\n']);
        if h.is_empty() {
            break;
        }
        let (k, v) = h.split_once(':')?;
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    let _ = reader.get_ref().set_read_timeout(None);
    let (raw_path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.clone(), String::new()),
    };
    let mut req = Request {
        method,
        path: unescape(&raw_path).unwrap_or_else(|| raw_path.clone()),
        raw_path,
        query,
        host: String::new(),
        headers,
        body: Vec::new(),
        body_too_large: false,
    };
    req.host = req.header("Host").unwrap_or("").to_string();
    if req
        .header("Transfer-Encoding")
        .is_some_and(|t| t.eq_ignore_ascii_case("chunked"))
    {
        loop {
            let mut size = String::new();
            reader.read_line(&mut size).ok()?;
            let n = usize::from_str_radix(size.trim().split(';').next()?.trim(), 16).ok()?;
            if n == 0 {
                let mut end = String::new();
                loop {
                    end.clear();
                    reader.read_line(&mut end).ok()?;
                    if end.trim().is_empty() {
                        break;
                    }
                }
                break;
            }
            let mut chunk = vec![0u8; n];
            reader.read_exact(&mut chunk).ok()?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf).ok()?;
            if req.body.len() + n > max_body {
                req.body_too_large = true;
            }
            req.body.extend_from_slice(&chunk);
        }
    } else if let Some(len) = req.header("Content-Length") {
        let n: usize = len.parse().ok()?;
        let mut body = vec![0u8; n];
        reader.read_exact(&mut body).ok()?;
        req.body_too_large = n > max_body;
        req.body = body;
    }
    Some(req)
}

/// Writes a whole response; HEAD answers carry no body.
pub fn write_response(
    stream: &mut TcpStream,
    req_method: &str,
    r: &Response,
    close: bool,
) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", r.status, status_text(r.status));
    for (k, v) in &r.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n", r.body.len()));
    head.push_str(&format!(
        "Date: {}\r\n",
        chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S GMT")
    ));
    if close {
        head.push_str("Connection: close\r\n");
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    if req_method != "HEAD" {
        out.extend_from_slice(&r.body);
    }
    stream.write_all(&out)?;
    stream.flush()
}

/// Starts a streamed (chunked) answer.
pub fn write_stream_head(
    stream: &mut TcpStream,
    headers: &[(String, String)],
) -> std::io::Result<()> {
    let mut head = String::from("HTTP/1.1 200 OK\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!(
        "Date: {}\r\n",
        chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S GMT")
    ));
    head.push_str("Transfer-Encoding: chunked\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    stream.flush()
}

pub fn write_chunk(stream: &mut TcpStream, data: &[u8]) -> std::io::Result<()> {
    let mut out = format!("{:x}\r\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\r\n");
    stream.write_all(&out)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_clean_as_go_mux_does() {
        assert_eq!(clean_path("/api//meta"), "/api/meta");
        assert_eq!(clean_path("/a/../b/"), "/b/");
        assert_eq!(clean_path("/"), "/");
        assert_eq!(clean_path("/x/./y"), "/x/y");
        assert_eq!(unescape("/a%2Fb").as_deref(), Some("/a/b"));
        assert_eq!(unescape("/a%zz"), None);
        assert_eq!(unescape("/a%2"), None);
    }
}
