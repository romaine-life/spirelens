//! Go's flag package as spirelens-db's commands used it (flag.NewFlagSet with ExitOnError):
//! `-name`, `--name`, `-name=value` and `-name value`, a bool flag taking `=value` only,
//! parsing stopping at the first argument that isn't a flag or after `--`, `-h` and
//! `-help` printing the usage and exiting 0, and any other mistake printing Go's message and
//! the usage on stderr and exiting 2.

use std::collections::BTreeMap;
use std::io::Write;

use crate::gojson::go_quote;

#[derive(Clone)]
pub enum Kind {
    /// flag.String with its default.
    Str(String),
    /// flag.Bool, default false.
    Bool,
    /// A repeatable string flag (spirelens-db's stringList).
    List,
    /// A string flag that remembers whether it was given (spirelens-db's optString).
    Opt,
}

pub struct Def {
    pub name: &'static str,
    pub usage: String,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Str(String),
    Bool(bool),
    List(Vec<String>),
    Opt(Option<String>),
}

/// The parsed values of one flag set, by name.
pub struct Values(BTreeMap<&'static str, Value>);

impl Values {
    pub fn str(&self, name: &str) -> String {
        match self.0.get(name) {
            Some(Value::Str(s)) => s.clone(),
            _ => String::new(),
        }
    }

    pub fn bool(&self, name: &str) -> bool {
        matches!(self.0.get(name), Some(Value::Bool(true)))
    }

    pub fn list(&self, name: &str) -> Vec<String> {
        match self.0.get(name) {
            Some(Value::List(l)) => l.clone(),
            _ => Vec::new(),
        }
    }

    pub fn opt(&self, name: &str) -> Option<String> {
        match self.0.get(name) {
            Some(Value::Opt(o)) => o.clone(),
            _ => None,
        }
    }
}

pub struct FlagSet {
    pub name: &'static str,
    pub defs: Vec<Def>,
}

fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

impl FlagSet {
    pub fn new(name: &'static str) -> FlagSet {
        FlagSet {
            name,
            defs: Vec::new(),
        }
    }

    pub fn string(&mut self, name: &'static str, default: &str, usage: &str) {
        self.defs.push(Def {
            name,
            usage: usage.to_string(),
            kind: Kind::Str(default.to_string()),
        });
    }

    pub fn boolean(&mut self, name: &'static str, usage: &str) {
        self.defs.push(Def {
            name,
            usage: usage.to_string(),
            kind: Kind::Bool,
        });
    }

    pub fn list(&mut self, name: &'static str, usage: &str) {
        self.defs.push(Def {
            name,
            usage: usage.to_string(),
            kind: Kind::List,
        });
    }

    pub fn opt(&mut self, name: &'static str, usage: &str) {
        self.defs.push(Def {
            name,
            usage: usage.to_string(),
            kind: Kind::Opt,
        });
    }

    /// Go's defaultUsage: "Usage of <name>:" and PrintDefaults, flags in name order.
    pub fn usage(&self) -> String {
        let mut out = format!("Usage of {}:\n", self.name);
        let mut defs: Vec<&Def> = self.defs.iter().collect();
        defs.sort_by_key(|d| d.name);
        for d in defs {
            let mut b = format!("  -{}", d.name);
            let (name, usage) = unquote_usage(d);
            if !name.is_empty() {
                b.push(' ');
                b.push_str(&name);
            }
            if b.len() <= 4 {
                b.push('\t');
            } else {
                b.push_str("\n    \t");
            }
            b.push_str(&usage.replace('\n', "\n    \t"));
            if let Kind::Str(default) = &d.kind
                && !default.is_empty()
            {
                b.push_str(&format!(" (default {})", go_quote(default)));
            }
            out.push_str(&b);
            out.push('\n');
        }
        out
    }

    /// Parses `args`; Err is the exit code after Go's message and usage went to stderr
    /// (0 for -h).
    pub fn parse(&self, args: &[String]) -> Result<Values, i32> {
        let mut values = BTreeMap::new();
        for d in &self.defs {
            let v = match &d.kind {
                Kind::Str(s) => Value::Str(s.clone()),
                Kind::Bool => Value::Bool(false),
                Kind::List => Value::List(Vec::new()),
                Kind::Opt => Value::Opt(None),
            };
            values.insert(d.name, v);
        }
        let mut i = 0;
        while i < args.len() {
            let s = &args[i];
            if s.len() < 2 || !s.starts_with('-') {
                break;
            }
            let mut minuses = 1;
            if s.as_bytes()[1] == b'-' {
                minuses = 2;
                if s.len() == 2 {
                    break;
                }
            }
            let name = &s[minuses..];
            if name.is_empty() || name.starts_with('-') || name.starts_with('=') {
                return Err(self.fail(&format!("bad flag syntax: {s}")));
            }
            i += 1;
            let (name, value) = match name.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (name, None),
            };
            let Some(def) = self.defs.iter().find(|d| d.name == name) else {
                if name == "help" || name == "h" {
                    let _ = std::io::stderr().write_all(self.usage().as_bytes());
                    return Err(0);
                }
                return Err(self.fail(&format!("flag provided but not defined: -{name}")));
            };
            match &def.kind {
                Kind::Bool => {
                    let v = match value {
                        None => true,
                        Some(v) => match parse_bool(&v) {
                            Some(b) => b,
                            None => {
                                return Err(self.fail(&format!(
                                    "invalid boolean value {} for -{name}: parse error",
                                    go_quote(&v)
                                )));
                            }
                        },
                    };
                    values.insert(def.name, Value::Bool(v));
                }
                kind => {
                    let v = match value {
                        Some(v) => v,
                        None if i < args.len() => {
                            i += 1;
                            args[i - 1].clone()
                        }
                        None => return Err(self.fail(&format!("flag needs an argument: -{name}"))),
                    };
                    match kind {
                        Kind::List => {
                            if let Some(Value::List(l)) = values.get_mut(def.name) {
                                l.push(v);
                            }
                        }
                        Kind::Opt => {
                            values.insert(def.name, Value::Opt(Some(v)));
                        }
                        _ => {
                            values.insert(def.name, Value::Str(v));
                        }
                    }
                }
            }
        }
        Ok(Values(values))
    }

    fn fail(&self, msg: &str) -> i32 {
        let mut e = std::io::stderr();
        let _ = writeln!(e, "{msg}");
        let _ = e.write_all(self.usage().as_bytes());
        2
    }
}

/// flag.UnquoteUsage: a back-quoted name in the usage, else the value's type word.
fn unquote_usage(d: &Def) -> (String, String) {
    let u = &d.usage;
    if let Some(i) = u.find('`')
        && let Some(j) = u[i + 1..].find('`')
    {
        let j = i + 1 + j;
        let name = u[i + 1..j].to_string();
        return (name.clone(), format!("{}{}{}", &u[..i], name, &u[j + 1..]));
    }
    let name = match d.kind {
        Kind::Bool => "",
        Kind::Str(_) => "string",
        Kind::List | Kind::Opt => "value",
    };
    (name.to_string(), u.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set() -> FlagSet {
        let mut fs = FlagSet::new("ingest");
        fs.string("db", r"C:\x\spirelens.db", "database file");
        fs.boolean("force", "re-ingest every source even if unchanged");
        fs.list("history", "game saves\\history directory (repeatable)");
        fs.opt("backup-to", "backup destination");
        fs
    }

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn flags_parse_as_go_parses_them() {
        let v = set()
            .parse(&args(&[
                "--db",
                "a.db",
                "-force",
                "-history=h1",
                "--history",
                "h2",
                "-backup-to",
                "",
                "rest",
                "-force=false",
            ]))
            .unwrap();
        assert_eq!(v.str("db"), "a.db");
        assert!(v.bool("force"));
        assert_eq!(v.list("history"), vec!["h1", "h2"]);
        assert_eq!(v.opt("backup-to"), Some(String::new()));
        let v = set().parse(&args(&["--", "-force"])).unwrap();
        assert!(!v.bool("force"));
        assert_eq!(v.opt("backup-to"), None);
        assert_eq!(v.str("db"), r"C:\x\spirelens.db");
    }

    #[test]
    fn usage_lists_flags_as_go_does() {
        assert_eq!(
            set().usage(),
            "Usage of ingest:\n  -backup-to value\n    \tbackup destination\n  -db string\n    \tdatabase file (default \"C:\\\\x\\\\spirelens.db\")\n  -force\n    \tre-ingest every source even if unchanged\n  -history value\n    \tgame saves\\history directory (repeatable)\n"
        );
    }
}
