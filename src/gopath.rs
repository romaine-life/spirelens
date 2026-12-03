//! Go's path/filepath for the paths spirelens-db writes into its database and prints: Clean,
//! Join, Dir, Base and Ext with Windows's rules on Windows (volume names, either slash, `\`
//! written) and Unix's elsewhere, Glob for the history folders, and ReadDir's name order.

use std::fs;
use std::io;
use std::path::Path;

#[cfg(windows)]
pub const SEP: u8 = b'\\';
#[cfg(not(windows))]
pub const SEP: u8 = b'/';

pub fn is_sep(c: u8) -> bool {
    if cfg!(windows) {
        c == b'\\' || c == b'/'
    } else {
        c == b'/'
    }
}

fn has_prefix_fold(p: &[u8], prefix: &[u8]) -> bool {
    if p.len() < prefix.len() {
        return false;
    }
    for (i, &c) in prefix.iter().enumerate() {
        if is_sep(c) {
            if !is_sep(p[i]) {
                return false;
            }
        } else if !p[i].eq_ignore_ascii_case(&c) {
            return false;
        }
    }
    !(p.len() > prefix.len() && !is_sep(p[prefix.len()]))
}

fn unc_len(p: &[u8], prefix_len: usize) -> usize {
    let mut count = 0;
    for (i, &c) in p.iter().enumerate().skip(prefix_len) {
        if is_sep(c) {
            count += 1;
            if count == 2 {
                return i;
            }
        }
    }
    p.len()
}

/// The length of the volume name a path starts with (Go's volumeNameLen).
pub fn volume_len(path: &str) -> usize {
    if !cfg!(windows) {
        return 0;
    }
    let p = path.as_bytes();
    if p.len() >= 2 && p[1] == b':' {
        return 2;
    }
    if p.is_empty() || !is_sep(p[0]) {
        return 0;
    }
    if has_prefix_fold(p, br"\\.\UNC") {
        return unc_len(p, br"\\.\UNC\".len());
    }
    if has_prefix_fold(p, br"\\.") || has_prefix_fold(p, br"\\?") || has_prefix_fold(p, br"\??") {
        if p.len() == 3 {
            return 3;
        }
        let rest = &p[4..];
        match rest.iter().position(|&c| is_sep(c)) {
            None => return p.len(),
            Some(i) => return 4 + i,
        }
    }
    if p.len() >= 2 && is_sep(p[1]) {
        return unc_len(p, 2);
    }
    0
}

fn from_slash(s: String) -> String {
    if cfg!(windows) {
        s.replace('/', "\\")
    } else {
        s
    }
}

/// filepath.Clean.
pub fn clean(path: &str) -> String {
    let vol_len = volume_len(path);
    let vol = &path[..vol_len];
    let p = &path.as_bytes()[vol_len..];
    if p.is_empty() {
        let o = path.as_bytes();
        if vol_len > 1 && is_sep(o[0]) && is_sep(o[1]) {
            return from_slash(path.to_string());
        }
        return format!("{path}.");
    }
    let rooted = is_sep(p[0]);
    let n = p.len();
    let mut out: Vec<u8> = Vec::with_capacity(n + 2);
    let (mut r, mut dotdot) = (0usize, 0usize);
    if rooted {
        out.push(SEP);
        r = 1;
        dotdot = 1;
    }
    while r < n {
        if is_sep(p[r]) || (p[r] == b'.' && (r + 1 == n || is_sep(p[r + 1]))) {
            // an empty element, or "."
            r += 1;
        } else if p[r] == b'.' && p[r + 1] == b'.' && (r + 2 == n || is_sep(p[r + 2])) {
            r += 2;
            if out.len() > dotdot {
                // Go backs up over the element and the separator before it.
                let mut w = out.len() - 1;
                while w > dotdot && !is_sep(out[w]) {
                    w -= 1;
                }
                out.truncate(w);
            } else if !rooted {
                if !out.is_empty() {
                    out.push(SEP);
                }
                out.push(b'.');
                out.push(b'.');
                dotdot = out.len();
            }
        } else {
            if (rooted && out.len() != 1) || (!rooted && !out.is_empty()) {
                out.push(SEP);
            }
            while r < n && !is_sep(p[r]) {
                out.push(p[r]);
                r += 1;
            }
        }
    }
    if out.is_empty() {
        out.push(b'.');
    }
    // Go's lazybuf allocates only once the output differs from the input; postClean acts
    // only then.
    let modified = !p.starts_with(&out);
    if cfg!(windows) && vol_len == 0 && modified {
        let mut prepend: &[u8] = b"";
        for &c in &out {
            if is_sep(c) {
                break;
            }
            if c == b':' {
                prepend = b".\\";
                break;
            }
        }
        if prepend.is_empty()
            && out.len() >= 3
            && is_sep(out[0])
            && out[1] == b'?'
            && out[2] == b'?'
        {
            prepend = b"\\.";
        }
        if !prepend.is_empty() {
            let mut o = prepend.to_vec();
            o.extend_from_slice(&out);
            out = o;
        }
    }
    let s = String::from_utf8(out).unwrap_or_default();
    from_slash(format!("{vol}{s}"))
}

/// filepath.Join.
pub fn join(elems: &[&str]) -> String {
    if !cfg!(windows) {
        let parts: Vec<&str> = elems.iter().copied().filter(|e| !e.is_empty()).collect();
        if parts.is_empty() {
            return String::new();
        }
        return clean(&parts.join("/"));
    }
    let mut b = String::new();
    let mut last: u8 = 0;
    for e in elems {
        let mut e: &str = e;
        if b.is_empty() {
        } else if is_sep(last) {
            while !e.is_empty() && is_sep(e.as_bytes()[0]) {
                e = &e[1..];
            }
            if b.len() == 1 && e.starts_with("??") && (e.len() == 2 || is_sep(e.as_bytes()[2])) {
                b.push_str(".\\");
            }
        } else if last == b':' {
        } else {
            b.push('\\');
            last = b'\\';
        }
        if !e.is_empty() {
            b.push_str(e);
            last = *e.as_bytes().last().unwrap();
        }
    }
    if b.is_empty() {
        return String::new();
    }
    clean(&b)
}

pub fn join2(a: &str, b: &str) -> String {
    join(&[a, b])
}

/// filepath.VolumeName.
pub fn volume_name(path: &str) -> String {
    from_slash(path[..volume_len(path)].to_string())
}

/// filepath.Dir.
pub fn dir(path: &str) -> String {
    let vol = volume_name(path);
    let vlen = volume_len(path);
    let p = path.as_bytes();
    let mut i = p.len() as isize - 1;
    while i >= vlen as isize && !is_sep(p[i as usize]) {
        i -= 1;
    }
    let d = clean(&path[vlen..(i + 1) as usize]);
    if d == "." && vol.len() > 2 {
        return vol;
    }
    format!("{vol}{d}")
}

/// filepath.Base.
pub fn base(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let mut p = path;
    while !p.is_empty() && is_sep(*p.as_bytes().last().unwrap()) {
        p = &p[..p.len() - 1];
    }
    p = &p[volume_len(p)..];
    let b = p.as_bytes();
    let mut i = b.len() as isize - 1;
    while i >= 0 && !is_sep(b[i as usize]) {
        i -= 1;
    }
    if i >= 0 {
        p = &p[(i + 1) as usize..];
    }
    if p.is_empty() {
        return (SEP as char).to_string();
    }
    p.to_string()
}

/// filepath.Ext.
pub fn ext(path: &str) -> &str {
    let b = path.as_bytes();
    let mut i = b.len();
    while i > 0 && !is_sep(b[i - 1]) {
        i -= 1;
        if b[i] == b'.' {
            return &path[i..];
        }
    }
    ""
}

/// filepath.ToSlash.
pub fn to_slash(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_string()
    }
}

/// A file name as Go sees it: UTF-16 converted with unpaired surrogates as U+FFFD.
pub fn name_of(name: &std::ffi::OsStr) -> String {
    name.to_string_lossy().into_owned()
}

/// One entry of os.ReadDir.
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub entry: fs::DirEntry,
}

/// os.ReadDir: the directory's entries sorted by name.
pub fn read_dir(dir: &str) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for e in fs::read_dir(os_path(dir))? {
        let e = e?;
        let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
        out.push(Entry {
            name: name_of(&e.file_name()),
            is_dir,
            entry: e,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// A Go path string as a path for the file system.
pub fn os_path(p: &str) -> &Path {
    Path::new(p)
}

fn has_meta(p: &str) -> bool {
    if cfg!(windows) {
        p.contains(['*', '?', '['])
    } else {
        p.contains(['*', '?', '[', '\\'])
    }
}

/// filepath.Match for the patterns used here: `*` matches any run of characters, every
/// other character itself.
fn matches(pattern: &str, name: &str) -> bool {
    fn go(p: &[char], n: &[char]) -> bool {
        match p.first() {
            None => n.is_empty(),
            Some('*') => (0..=n.len()).any(|i| go(&p[1..], &n[i..])),
            Some(c) => n.first() == Some(c) && go(&p[1..], &n[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    go(&p, &n)
}

fn split(path: &str) -> (&str, &str) {
    let vol = volume_len(path);
    let b = path.as_bytes();
    let mut i = b.len();
    while i > vol && !is_sep(b[i - 1]) {
        i -= 1;
    }
    (&path[..i], &path[i..])
}

fn clean_glob_path(path: &str) -> String {
    let vollen = volume_len(path);
    if path.is_empty() {
        return ".".to_string();
    }
    if vollen + 1 == path.len() && is_sep(*path.as_bytes().last().unwrap()) {
        return path.to_string();
    }
    if cfg!(windows) && vollen == path.len() && path.len() == 2 {
        return format!("{path}.");
    }
    path[..path.len() - 1].to_string()
}

fn glob_in(dir: &str, pattern: &str, out: &mut Vec<String>) {
    match fs::metadata(os_path(dir)) {
        Ok(m) if m.is_dir() => {}
        _ => return,
    }
    let Ok(rd) = fs::read_dir(os_path(dir)) else {
        return;
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .map(|e| name_of(&e.file_name()))
        .collect();
    names.sort();
    for n in names {
        if matches(pattern, &n) {
            out.push(join2(dir, &n));
        }
    }
}

/// filepath.Glob for `*` patterns.
pub fn glob(pattern: &str) -> Vec<String> {
    if !has_meta(pattern) {
        return if fs::symlink_metadata(os_path(pattern)).is_ok() {
            vec![pattern.to_string()]
        } else {
            vec![]
        };
    }
    let (d, file) = split(pattern);
    let d = clean_glob_path(d);
    let vol = volume_len(&d);
    let mut out = Vec::new();
    if !has_meta(&d[vol..]) {
        glob_in(&d, file, &mut out);
        return out;
    }
    if d == pattern {
        return out;
    }
    for m in glob(&d) {
        glob_in(&m, file, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_paths_clean_and_join_as_go_does() {
        for (input, want) in [
            (r"C:\a\b\..\c", r"C:\a\c"),
            ("C:/a//b/", r"C:\a\b"),
            (
                r"\\NelsonNAS\files\Games\SpireLens",
                r"\\NelsonNAS\files\Games\SpireLens",
            ),
            (r"\\NelsonNAS\files", r"\\NelsonNAS\files"),
            ("", "."),
            ("a/../c:", r".\c:"),
            ("C:", "C:."),
            (r"a\b", r"a\b"),
        ] {
            assert_eq!(clean(input), want, "{input}");
        }
        assert_eq!(join(&[r"C:\x\", "y"]), r"C:\x\y");
        assert_eq!(join(&["", "SlayTheSpire2"]), "SlayTheSpire2");
        assert_eq!(join(&["C:", "f"]), "C:f");
        assert_eq!(dir(r"C:\a\b.db"), r"C:\a");
        assert_eq!(dir("x.db"), ".");
        assert_eq!(dir(r"\\host\share\x"), r"\\host\share\");
        assert_eq!(base(r"C:\a\b\"), "b");
        assert_eq!(ext("abc.json.repair.bak"), ".bak");
        assert_eq!(ext(r"a.b\c"), "");
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_paths_clean_and_join_as_go_does() {
        assert_eq!(clean("/a/b/../c/"), "/a/c");
        assert_eq!(join(&["", "SlayTheSpire2"]), "SlayTheSpire2");
        assert_eq!(dir("/a/b.db"), "/a");
        assert_eq!(base("/a/b/"), "b");
    }

    #[test]
    fn star_matches_any_run() {
        assert!(matches("profile*", "profile1"));
        assert!(matches("profile*", "profile"));
        assert!(!matches("profile*", "Profile1"));
        assert!(matches("*", "x"));
    }
}
