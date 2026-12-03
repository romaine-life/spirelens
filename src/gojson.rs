//! JSON as Go's encoding/json reads and writes it, which spirelens-db's files, database rows
//! and web answers were made with. The Go program stored Go's error text in the database
//! (`source_files.message`) and printed it in its warnings, and its decoding rules decide
//! which rows a malformed file yields, so this module keeps both:
//!
//! - [`validate`] is Go's scanner (`checkValid`), with its error wording;
//! - [`parse`] builds the value tree a valid document holds, strings decoded as Go decodes
//!   them (invalid UTF-8 and lone surrogates become U+FFFD) and every value's exact bytes
//!   kept, for what Go held as a `json.RawMessage`;
//! - [`Dec`] decodes a tree into typed fields with Go's rules: case-insensitive keys, the
//!   last of a repeated key winning, a mistyped value recorded as the first error while the
//!   rest still decodes, and the error's text;
//! - [`W`] writes JSON as Go's `json.Marshal` and `json.Encoder` do (HTML escaping, the
//!   escapes Go uses, its float layout), and [`indent`] is `json.MarshalIndent`'s layout.

use std::fmt::Write as _;

// ------------------------------------------------------------------ scanner

#[derive(Clone, Copy, PartialEq)]
enum St {
    BeginValueOrEmpty,
    BeginValue,
    BeginStringOrEmpty,
    BeginString,
    EndValue,
    EndTop,
    InString,
    InStringEsc,
    InStringEscU,
    InStringEscU1,
    InStringEscU12,
    InStringEscU123,
    Neg,
    One,
    Zero,
    Dot,
    Dot0,
    E,
    ESign,
    E0,
    T,
    Tr,
    Tru,
    F,
    Fa,
    Fal,
    Fals,
    N,
    Nu,
    Nul,
    Error,
}

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Continue,
    BeginLiteral,
    BeginObject,
    ObjectKey,
    ObjectValue,
    EndObject,
    BeginArray,
    ArrayValue,
    EndArray,
    SkipSpace,
    End,
    Error,
}

const PARSE_OBJECT_KEY: u8 = 0;
const PARSE_OBJECT_VALUE: u8 = 1;
const PARSE_ARRAY_VALUE: u8 = 2;
const MAX_NESTING_DEPTH: usize = 10000;

/// Go's `scanner`: a byte-at-a-time state machine whose errors read as Go's do.
struct Scanner {
    step: St,
    end_top: bool,
    parse_state: Vec<u8>,
    err: Option<String>,
}

fn is_space(c: u8) -> bool {
    c <= b' ' && (c == b' ' || c == b'\t' || c == b'\r' || c == b'\n')
}

/// Go's `quoteChar`: the byte as a rune (Latin-1), quoted as strconv.Quote quotes it.
fn quote_char(c: u8) -> String {
    if c == b'\'' {
        return r"'\''".to_string();
    }
    if c == b'"' {
        return "'\"'".to_string();
    }
    let q = go_quote(&(c as char).to_string());
    format!("'{}'", &q[1..q.len() - 1])
}

impl Scanner {
    fn new() -> Scanner {
        Scanner {
            step: St::BeginValue,
            end_top: false,
            parse_state: Vec::new(),
            err: None,
        }
    }

    fn error(&mut self, c: u8, context: &str) -> Op {
        self.step = St::Error;
        self.err = Some(format!("invalid character {} {}", quote_char(c), context));
        Op::Error
    }

    fn push(&mut self, s: u8) -> Op {
        self.parse_state.push(s);
        if self.parse_state.len() <= MAX_NESTING_DEPTH {
            return Op::Continue;
        }
        self.step = St::Error;
        self.err = Some("exceeded max depth".to_string());
        Op::Error
    }

    fn pop(&mut self) {
        self.parse_state.pop();
        if self.parse_state.is_empty() {
            self.step = St::EndTop;
            self.end_top = true;
        } else {
            self.step = St::EndValue;
        }
    }

    /// Go's scanner.eof: a space is fed so a number at the end completes.
    fn eof(&mut self) -> Result<(), String> {
        if let Some(e) = &self.err {
            return Err(e.clone());
        }
        if self.end_top {
            return Ok(());
        }
        self.feed(b' ');
        if self.end_top {
            return Ok(());
        }
        if self.err.is_none() {
            self.err = Some("unexpected end of JSON input".to_string());
        }
        Err(self.err.clone().unwrap())
    }

    fn feed(&mut self, c: u8) -> Op {
        match self.step {
            St::BeginValueOrEmpty => {
                if is_space(c) {
                    return Op::SkipSpace;
                }
                if c == b']' {
                    return self.end_value(c);
                }
                self.begin_value(c)
            }
            St::BeginValue => self.begin_value(c),
            St::BeginStringOrEmpty => {
                if is_space(c) {
                    return Op::SkipSpace;
                }
                if c == b'}' {
                    let n = self.parse_state.len();
                    self.parse_state[n - 1] = PARSE_OBJECT_VALUE;
                    return self.end_value(c);
                }
                self.begin_string(c)
            }
            St::BeginString => self.begin_string(c),
            St::EndValue => self.end_value(c),
            St::EndTop => {
                if !is_space(c) {
                    self.error(c, "after top-level value");
                }
                Op::End
            }
            St::InString => {
                if c == b'"' {
                    self.step = St::EndValue;
                    return Op::Continue;
                }
                if c == b'\\' {
                    self.step = St::InStringEsc;
                    return Op::Continue;
                }
                if c < 0x20 {
                    return self.error(c, "in string literal");
                }
                Op::Continue
            }
            St::InStringEsc => match c {
                b'b' | b'f' | b'n' | b'r' | b't' | b'\\' | b'/' | b'"' => {
                    self.step = St::InString;
                    Op::Continue
                }
                b'u' => {
                    self.step = St::InStringEscU;
                    Op::Continue
                }
                _ => self.error(c, "in string escape code"),
            },
            St::InStringEscU | St::InStringEscU1 | St::InStringEscU12 | St::InStringEscU123 => {
                if c.is_ascii_hexdigit() {
                    self.step = match self.step {
                        St::InStringEscU => St::InStringEscU1,
                        St::InStringEscU1 => St::InStringEscU12,
                        St::InStringEscU12 => St::InStringEscU123,
                        _ => St::InString,
                    };
                    return Op::Continue;
                }
                self.error(c, "in \\u hexadecimal character escape")
            }
            St::Neg => {
                if c == b'0' {
                    self.step = St::Zero;
                    return Op::Continue;
                }
                if (b'1'..=b'9').contains(&c) {
                    self.step = St::One;
                    return Op::Continue;
                }
                self.error(c, "in numeric literal")
            }
            St::One => {
                if c.is_ascii_digit() {
                    return Op::Continue;
                }
                self.zero(c)
            }
            St::Zero => self.zero(c),
            St::Dot => {
                if c.is_ascii_digit() {
                    self.step = St::Dot0;
                    return Op::Continue;
                }
                self.error(c, "after decimal point in numeric literal")
            }
            St::Dot0 => {
                if c.is_ascii_digit() {
                    return Op::Continue;
                }
                if c == b'e' || c == b'E' {
                    self.step = St::E;
                    return Op::Continue;
                }
                self.end_value(c)
            }
            St::E => {
                if c == b'+' || c == b'-' {
                    self.step = St::ESign;
                    return Op::Continue;
                }
                self.e_sign(c)
            }
            St::ESign => self.e_sign(c),
            St::E0 => {
                if c.is_ascii_digit() {
                    return Op::Continue;
                }
                self.end_value(c)
            }
            St::T => self.lit(c, b'r', St::Tr, "in literal true (expecting 'r')"),
            St::Tr => self.lit(c, b'u', St::Tru, "in literal true (expecting 'u')"),
            St::Tru => self.lit(c, b'e', St::EndValue, "in literal true (expecting 'e')"),
            St::F => self.lit(c, b'a', St::Fa, "in literal false (expecting 'a')"),
            St::Fa => self.lit(c, b'l', St::Fal, "in literal false (expecting 'l')"),
            St::Fal => self.lit(c, b's', St::Fals, "in literal false (expecting 's')"),
            St::Fals => self.lit(c, b'e', St::EndValue, "in literal false (expecting 'e')"),
            St::N => self.lit(c, b'u', St::Nu, "in literal null (expecting 'u')"),
            St::Nu => self.lit(c, b'l', St::Nul, "in literal null (expecting 'l')"),
            St::Nul => self.lit(c, b'l', St::EndValue, "in literal null (expecting 'l')"),
            St::Error => Op::Error,
        }
    }

    fn lit(&mut self, c: u8, want: u8, next: St, context: &str) -> Op {
        if c == want {
            self.step = next;
            return Op::Continue;
        }
        self.error(c, context)
    }

    fn begin_value(&mut self, c: u8) -> Op {
        if is_space(c) {
            return Op::SkipSpace;
        }
        match c {
            b'{' => {
                self.step = St::BeginStringOrEmpty;
                if self.push(PARSE_OBJECT_KEY) == Op::Error {
                    return Op::Error;
                }
                Op::BeginObject
            }
            b'[' => {
                self.step = St::BeginValueOrEmpty;
                if self.push(PARSE_ARRAY_VALUE) == Op::Error {
                    return Op::Error;
                }
                Op::BeginArray
            }
            b'"' => {
                self.step = St::InString;
                Op::BeginLiteral
            }
            b'-' => {
                self.step = St::Neg;
                Op::BeginLiteral
            }
            b'0' => {
                self.step = St::Zero;
                Op::BeginLiteral
            }
            b't' => {
                self.step = St::T;
                Op::BeginLiteral
            }
            b'f' => {
                self.step = St::F;
                Op::BeginLiteral
            }
            b'n' => {
                self.step = St::N;
                Op::BeginLiteral
            }
            b'1'..=b'9' => {
                self.step = St::One;
                Op::BeginLiteral
            }
            _ => self.error(c, "looking for beginning of value"),
        }
    }

    fn begin_string(&mut self, c: u8) -> Op {
        if is_space(c) {
            return Op::SkipSpace;
        }
        if c == b'"' {
            self.step = St::InString;
            return Op::BeginLiteral;
        }
        self.error(c, "looking for beginning of object key string")
    }

    fn zero(&mut self, c: u8) -> Op {
        if c == b'.' {
            self.step = St::Dot;
            return Op::Continue;
        }
        if c == b'e' || c == b'E' {
            self.step = St::E;
            return Op::Continue;
        }
        self.end_value(c)
    }

    fn e_sign(&mut self, c: u8) -> Op {
        if c.is_ascii_digit() {
            self.step = St::E0;
            return Op::Continue;
        }
        self.error(c, "in exponent of numeric literal")
    }

    fn end_value(&mut self, c: u8) -> Op {
        let n = self.parse_state.len();
        if n == 0 {
            self.step = St::EndTop;
            self.end_top = true;
            if !is_space(c) {
                self.error(c, "after top-level value");
            }
            return Op::End;
        }
        if is_space(c) {
            self.step = St::EndValue;
            return Op::SkipSpace;
        }
        match self.parse_state[n - 1] {
            PARSE_OBJECT_KEY => {
                if c == b':' {
                    self.parse_state[n - 1] = PARSE_OBJECT_VALUE;
                    self.step = St::BeginValue;
                    return Op::ObjectKey;
                }
                self.error(c, "after object key")
            }
            PARSE_OBJECT_VALUE => {
                if c == b',' {
                    self.parse_state[n - 1] = PARSE_OBJECT_KEY;
                    self.step = St::BeginString;
                    return Op::ObjectValue;
                }
                if c == b'}' {
                    self.pop();
                    return Op::EndObject;
                }
                self.error(c, "after object key:value pair")
            }
            _ => {
                if c == b',' {
                    self.step = St::BeginValue;
                    return Op::ArrayValue;
                }
                if c == b']' {
                    self.pop();
                    return Op::EndArray;
                }
                self.error(c, "after array element")
            }
        }
    }
}

/// Go's checkValid: Ok for one complete JSON value with only whitespace around it.
pub fn validate(data: &[u8]) -> Result<(), String> {
    let mut s = Scanner::new();
    for &c in data {
        if s.feed(c) == Op::Error {
            return Err(s.err.unwrap());
        }
    }
    s.eof()
}

/// What `json.NewDecoder(r).Decode` reads: the first value of `data`, or Go's error for it
/// ("EOF" for nothing, "unexpected EOF" for a value cut short). What follows the value is
/// never looked at, as Go's Decoder leaves it unread.
pub fn first_value(data: &[u8]) -> Result<&[u8], String> {
    let mut s = Scanner::new();
    for (i, &c) in data.iter().enumerate() {
        match s.feed(c) {
            Op::End => return Ok(&data[..i]),
            Op::EndObject | Op::EndArray => {
                if s.end_value(b' ') == Op::End {
                    return Ok(&data[..=i]);
                }
            }
            Op::Error => return Err(s.err.unwrap()),
            _ => {}
        }
    }
    if s.feed(b' ') == Op::End {
        return Ok(data);
    }
    if data.iter().any(|&c| !is_space(c)) {
        return Err("unexpected EOF".to_string());
    }
    Err("EOF".to_string())
}

// ------------------------------------------------------------------ values

/// One JSON value and where its bytes are in the source.
#[derive(Clone, Debug)]
pub struct Val {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
}

impl Default for Val {
    fn default() -> Val {
        Val {
            kind: Kind::Null,
            start: 0,
            end: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Kind {
    Null,
    Bool(bool),
    Num,
    Str(String),
    Arr(Vec<Val>),
    Obj(Vec<(String, Val)>),
}

impl Val {
    /// The value's bytes in `src`: Go's json.RawMessage of it.
    pub fn raw<'a>(&self, src: &'a [u8]) -> &'a [u8] {
        &src[self.start..self.end]
    }

    /// The word Go's UnmarshalTypeError names this value by.
    fn what(&self) -> &'static str {
        match &self.kind {
            Kind::Null => "null",
            Kind::Bool(_) => "bool",
            Kind::Num => "number",
            Kind::Str(_) => "string",
            Kind::Arr(_) => "array",
            Kind::Obj(_) => "object",
        }
    }
}

/// Parses a document Go's Unmarshal would accept; the error is Go's syntax error.
pub fn parse(src: &[u8]) -> Result<Val, String> {
    validate(src)?;
    let mut p = Parser { s: src, i: 0 };
    Ok(p.value())
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && is_space(self.s[self.i]) {
            self.i += 1;
        }
    }

    fn value(&mut self) -> Val {
        self.ws();
        let start = self.i;
        let kind = match self.s[self.i] {
            b'{' => {
                self.i += 1;
                let mut fields = Vec::new();
                loop {
                    self.ws();
                    if self.s[self.i] == b'}' {
                        self.i += 1;
                        break;
                    }
                    let key = self.string();
                    self.ws();
                    self.i += 1; // ':'
                    let v = self.value();
                    fields.push((key, v));
                    self.ws();
                    if self.s[self.i] == b',' {
                        self.i += 1;
                        continue;
                    }
                    self.i += 1; // '}'
                    break;
                }
                Kind::Obj(fields)
            }
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                loop {
                    self.ws();
                    if self.s[self.i] == b']' {
                        self.i += 1;
                        break;
                    }
                    items.push(self.value());
                    self.ws();
                    if self.s[self.i] == b',' {
                        self.i += 1;
                        continue;
                    }
                    self.i += 1; // ']'
                    break;
                }
                Kind::Arr(items)
            }
            b'"' => Kind::Str(self.string()),
            b't' => {
                self.i += 4;
                Kind::Bool(true)
            }
            b'f' => {
                self.i += 5;
                Kind::Bool(false)
            }
            b'n' => {
                self.i += 4;
                Kind::Null
            }
            _ => {
                while self.i < self.s.len()
                    && matches!(
                        self.s[self.i],
                        b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
                    )
                {
                    self.i += 1;
                }
                Kind::Num
            }
        };
        Val {
            kind,
            start,
            end: self.i,
        }
    }

    /// A string token (the scanner has checked it), decoded as Go's unquote decodes.
    fn string(&mut self) -> String {
        let start = self.i + 1;
        let mut j = start;
        while self.s[j] != b'"' {
            if self.s[j] == b'\\' {
                j += 1;
            }
            j += 1;
        }
        self.i = j + 1;
        unquote(&self.s[start..j])
    }
}

fn getu4(s: &[u8]) -> Option<u32> {
    if s.len() < 6 || s[0] != b'\\' || s[1] != b'u' {
        return None;
    }
    u32::from_str_radix(std::str::from_utf8(&s[2..6]).ok()?, 16).ok()
}

fn is_surrogate(r: u32) -> bool {
    (0xd800..0xe000).contains(&r)
}

/// Go's unquoteBytes over a string body the scanner accepted.
fn unquote(s: &[u8]) -> String {
    let mut out = String::with_capacity(s.len());
    let mut r = 0;
    while r < s.len() {
        let c = s[r];
        if c == b'\\' {
            let e = s[r + 1];
            match e {
                b'"' | b'\\' | b'/' | b'\'' => {
                    out.push(e as char);
                    r += 2;
                }
                b'b' => {
                    out.push('\u{8}');
                    r += 2;
                }
                b'f' => {
                    out.push('\u{c}');
                    r += 2;
                }
                b'n' => {
                    out.push('\n');
                    r += 2;
                }
                b'r' => {
                    out.push('\r');
                    r += 2;
                }
                b't' => {
                    out.push('\t');
                    r += 2;
                }
                _ => {
                    // 'u'
                    let rr = getu4(&s[r..]).unwrap_or(0xfffd);
                    r += 6;
                    if is_surrogate(rr) {
                        let rr1 = getu4(&s[r..]);
                        if let Some(lo) = rr1
                            && (0xd800..0xdc00).contains(&rr)
                            && (0xdc00..0xe000).contains(&lo)
                        {
                            let ch = 0x10000 + ((rr - 0xd800) << 10) + (lo - 0xdc00);
                            out.push(char::from_u32(ch).unwrap_or('\u{fffd}'));
                            r += 6;
                            continue;
                        }
                        out.push('\u{fffd}');
                        continue;
                    }
                    out.push(char::from_u32(rr).unwrap_or('\u{fffd}'));
                }
            }
        } else if c < 0x80 {
            out.push(c as char);
            r += 1;
        } else {
            let (ch, size) = decode_rune(&s[r..]);
            out.push(ch);
            r += size;
        }
    }
    out
}

/// Go's utf8.DecodeRune: an invalid or short sequence is U+FFFD of one byte.
pub fn decode_rune(s: &[u8]) -> (char, usize) {
    let n = s.len();
    if n == 0 {
        return ('\u{fffd}', 0);
    }
    let c0 = s[0];
    if c0 < 0x80 {
        return (c0 as char, 1);
    }
    let (need, lo, hi, init) = match c0 {
        0xc2..=0xdf => (2, 0x80, 0xbf, (c0 & 0x1f) as u32),
        0xe0 => (3, 0xa0, 0xbf, (c0 & 0x0f) as u32),
        0xe1..=0xec | 0xee..=0xef => (3, 0x80, 0xbf, (c0 & 0x0f) as u32),
        0xed => (3, 0x80, 0x9f, (c0 & 0x0f) as u32),
        0xf0 => (4, 0x90, 0xbf, (c0 & 0x07) as u32),
        0xf1..=0xf3 => (4, 0x80, 0xbf, (c0 & 0x07) as u32),
        0xf4 => (4, 0x80, 0x8f, (c0 & 0x07) as u32),
        _ => return ('\u{fffd}', 1),
    };
    if n < need {
        return ('\u{fffd}', 1);
    }
    if s[1] < lo || s[1] > hi {
        return ('\u{fffd}', 1);
    }
    let mut r = (init << 6) | (s[1] & 0x3f) as u32;
    for &b in &s[2..need] {
        if !(0x80..=0xbf).contains(&b) {
            return ('\u{fffd}', 1);
        }
        r = (r << 6) | (b & 0x3f) as u32;
    }
    (char::from_u32(r).unwrap_or('\u{fffd}'), need)
}

/// Bytes as a Go string read as text: each invalid byte U+FFFD, as Go's range over a string
/// and its encoders see it.
pub fn lossy(s: &[u8]) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let (c, size) = decode_rune(&s[i..]);
        out.push(c);
        i += size.max(1);
    }
    out
}

// ------------------------------------------------------------------ decoding

/// Go's foldName: what a struct field's name matches case-insensitively.
fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c.to_ascii_uppercase());
        } else {
            let lower: String = c.to_lowercase().collect();
            for l in lower.chars() {
                out.extend(l.to_uppercase());
            }
        }
    }
    out
}

/// Decoding state: the first type error Go saves, an error that stops decoding at once, and
/// the struct and field path Go's errors name.
pub struct Dec<'a> {
    pub src: &'a [u8],
    saved: Option<String>,
    abort: Option<String>,
    struct_name: Option<&'static str>,
    stack: Vec<&'static str>,
}

impl<'a> Dec<'a> {
    pub fn new(src: &'a [u8]) -> Dec<'a> {
        Dec {
            src,
            saved: None,
            abort: None,
            struct_name: None,
            stack: Vec::new(),
        }
    }

    /// Go's result: an error that stopped the decode, else the first saved type error.
    pub fn finish(self) -> Result<(), String> {
        match self.abort.or(self.saved) {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    pub fn failed(&self) -> bool {
        self.abort.is_some()
    }

    /// Records an UnmarshalTypeError for `v` landing in a Go value of type `ty`.
    pub fn type_error(&mut self, what: String, ty: &str) {
        if self.saved.is_some() {
            return;
        }
        let msg = match self.struct_name {
            Some(s) => format!(
                "json: cannot unmarshal {what} into Go struct field {s}.{} of type {ty}",
                self.stack.join(".")
            ),
            None if !self.stack.is_empty() => format!(
                "json: cannot unmarshal {what} into Go struct field .{} of type {ty}",
                self.stack.join(".")
            ),
            None => format!("json: cannot unmarshal {what} into Go value of type {ty}"),
        };
        self.saved = Some(msg);
    }

    fn wrong(&mut self, v: &Val, ty: &str) {
        self.type_error(v.what().to_string(), ty);
    }

    /// A struct: each key of an object matched to a field name in `fields`, exactly or
    /// case-insensitively, and handed to `field` with the error context Go keeps. `name` is
    /// the struct's Go type name ("" for an anonymous struct), `ty` its full type text.
    pub fn object(
        &mut self,
        v: &Val,
        name: &'static str,
        ty: &str,
        fields: &[&'static str],
        mut field: impl FnMut(&mut Self, &'static str, &Val),
    ) {
        if self.abort.is_some() {
            return;
        }
        let Kind::Obj(members) = &v.kind else {
            if !matches!(v.kind, Kind::Null) {
                self.wrong(v, ty);
            }
            return;
        };
        for (key, val) in members {
            if self.abort.is_some() {
                return;
            }
            let f = fields
                .iter()
                .find(|f| **f == key.as_str())
                .or_else(|| {
                    let k = fold(key);
                    fields.iter().find(|f| fold(f) == k)
                })
                .copied();
            let Some(f) = f else { continue };
            let saved_struct = self.struct_name;
            let depth = self.stack.len();
            self.stack.push(f);
            self.struct_name = Some(name);
            field(self, f, val);
            self.stack.truncate(depth);
            self.struct_name = saved_struct;
        }
    }

    /// Whether a struct value (or pointer to one) gets allocated: anything but null.
    pub fn allocates(v: &Val) -> bool {
        !matches!(v.kind, Kind::Null)
    }

    /// `*int64`: null clears it; a value of another type still allocates it, as Go's
    /// indirect does before it reports the mismatch.
    pub fn opt_i64(&mut self, v: &Val, cur: &mut Option<i64>) {
        if matches!(v.kind, Kind::Null) {
            *cur = None;
            return;
        }
        if cur.is_none() {
            *cur = Some(0);
        }
        self.i64(v, cur.as_mut().unwrap(), "int64");
    }

    /// An integer field of Go type `ty` (int64 or int).
    pub fn i64(&mut self, v: &Val, cur: &mut i64, ty: &str) {
        match &v.kind {
            Kind::Null => {}
            Kind::Num => {
                let lit = std::str::from_utf8(v.raw(self.src)).unwrap_or("");
                match go_parse_int(lit) {
                    Some(n) => *cur = n,
                    None => self.type_error(format!("number {lit}"), ty),
                }
            }
            _ => self.wrong(v, ty),
        }
    }

    pub fn string(&mut self, v: &Val, cur: &mut String) {
        match &v.kind {
            Kind::Null => {}
            Kind::Str(s) => *cur = s.clone(),
            _ => self.wrong(v, "string"),
        }
    }

    pub fn opt_string(&mut self, v: &Val, cur: &mut Option<String>) {
        if matches!(v.kind, Kind::Null) {
            *cur = None;
            return;
        }
        self.string(v, cur.get_or_insert_with(String::new));
    }

    pub fn boolean(&mut self, v: &Val, cur: &mut bool) {
        match &v.kind {
            Kind::Null => {}
            Kind::Bool(b) => *cur = *b,
            _ => self.wrong(v, "bool"),
        }
    }

    pub fn opt_bool(&mut self, v: &Val, cur: &mut Option<bool>) {
        if matches!(v.kind, Kind::Null) {
            *cur = None;
            return;
        }
        self.boolean(v, cur.get_or_insert(false));
    }

    /// json.Number: a number's text, or a string holding a valid number.
    pub fn number(&mut self, v: &Val, cur: &mut String) {
        match &v.kind {
            Kind::Null => {}
            Kind::Num => *cur = String::from_utf8_lossy(v.raw(self.src)).into_owned(),
            Kind::Str(s) => {
                if valid_number(s) {
                    *cur = s.clone();
                } else if self.abort.is_none() {
                    self.abort = Some(format!(
                        "json: invalid number literal, trying to unmarshal {} into Number",
                        go_quote(&lossy(v.raw(self.src)))
                    ));
                }
            }
            _ => self.wrong(v, "json.Number"),
        }
    }

    /// json.RawMessage: the value's bytes, null as "null".
    pub fn raw(&self, v: &Val) -> Vec<u8> {
        v.raw(self.src).to_vec()
    }

    /// A slice: null clears it (Go's nil), an array decodes each element into a fresh one,
    /// anything else is a type error that leaves it as it was.
    pub fn slice<T: Default>(
        &mut self,
        v: &Val,
        cur: &mut Option<Vec<T>>,
        ty: &str,
        mut elem: impl FnMut(&mut Self, &Val, &mut T),
    ) {
        match &v.kind {
            Kind::Null => *cur = None,
            Kind::Arr(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    if self.abort.is_some() {
                        break;
                    }
                    let mut t = T::default();
                    elem(self, item, &mut t);
                    out.push(t);
                }
                *cur = Some(out);
            }
            _ => self.wrong(v, ty),
        }
    }

    /// `map[string]json.RawMessage`: each key's last value.
    pub fn raw_map(
        &mut self,
        v: &Val,
        cur: &mut Option<std::collections::BTreeMap<String, Vec<u8>>>,
    ) {
        match &v.kind {
            Kind::Null => *cur = None,
            Kind::Obj(members) => {
                let m = cur.get_or_insert_with(Default::default);
                for (k, val) in members {
                    m.insert(k.clone(), val.raw(self.src).to_vec());
                }
            }
            _ => self.wrong(v, "map[string]json.RawMessage"),
        }
    }
}

/// strconv.ParseInt(s, 10, 64).
pub fn go_parse_int(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let digits = match b.first() {
        Some(b'+') | Some(b'-') => &b[1..],
        _ => b,
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    s.parse::<i64>().ok()
}

/// Go's isValidNumber: the JSON number grammar.
pub fn valid_number(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() {
        return false;
    }
    let mut i = 0;
    if b[i] == b'-' {
        i += 1;
        if i == b.len() {
            return false;
        }
    }
    if b[i] == b'0' {
        i += 1;
    } else if (b'1'..=b'9').contains(&b[i]) {
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    } else {
        return false;
    }
    if i + 1 < b.len() && b[i] == b'.' && b[i + 1].is_ascii_digit() {
        i += 2;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    if i + 1 < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if b[i] == b'+' || b[i] == b'-' {
            i += 1;
            if i == b.len() {
                return false;
            }
        }
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    i == b.len()
}

// ------------------------------------------------------------------ encoding

/// strconv.Quote: Go's double-quoted form, printable runes as they are.
pub fn go_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{b}' => out.push_str("\\v"),
            c if go_is_print(c) => out.push(c),
            c if (c as u32) < 0x80 => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c if (c as u32) < 0x10000 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => {
                let _ = write!(out, "\\U{:08x}", c as u32);
            }
        }
    }
    out.push('"');
    out
}

/// strconv.IsPrint, close enough for what reaches it here: letters, marks, numbers,
/// punctuation, symbols and the ASCII space.
fn go_is_print(c: char) -> bool {
    use unicode_general_category::{GeneralCategory as G, get_general_category};
    if c == ' ' {
        return true;
    }
    !matches!(
        get_general_category(c),
        G::Control
            | G::Format
            | G::Surrogate
            | G::PrivateUse
            | G::Unassigned
            | G::SpaceSeparator
            | G::LineSeparator
            | G::ParagraphSeparator
    )
}

/// A JSON writer with Go's rules. `html` is json.Marshal's default HTML escaping (off for an
/// Encoder that called SetEscapeHTML(false)).
pub struct W {
    pub b: Vec<u8>,
    pub html: bool,
}

const HEX: &[u8; 16] = b"0123456789abcdef";

impl W {
    pub fn new(html: bool) -> W {
        W {
            b: Vec::new(),
            html,
        }
    }

    pub fn put(&mut self, s: &str) {
        self.b.extend_from_slice(s.as_bytes());
    }

    /// Go's encodeState.string over the bytes of a Go string.
    pub fn str_bytes(&mut self, s: &[u8]) {
        self.b.push(b'"');
        let mut i = 0;
        while i < s.len() {
            let c = s[i];
            if c < 0x80 {
                let safe = c >= 0x20
                    && c != b'"'
                    && c != b'\\'
                    && !(self.html && (c == b'<' || c == b'>' || c == b'&'));
                if safe {
                    self.b.push(c);
                } else {
                    match c {
                        b'\\' | b'"' => {
                            self.b.push(b'\\');
                            self.b.push(c);
                        }
                        b'\x08' => self.b.extend_from_slice(b"\\b"),
                        b'\x0c' => self.b.extend_from_slice(b"\\f"),
                        b'\n' => self.b.extend_from_slice(b"\\n"),
                        b'\r' => self.b.extend_from_slice(b"\\r"),
                        b'\t' => self.b.extend_from_slice(b"\\t"),
                        _ => {
                            self.b.extend_from_slice(b"\\u00");
                            self.b.push(HEX[(c >> 4) as usize]);
                            self.b.push(HEX[(c & 0xf) as usize]);
                        }
                    }
                }
                i += 1;
                continue;
            }
            let (r, size) = decode_rune(&s[i..]);
            if r == '\u{fffd}' && size == 1 {
                self.b.extend_from_slice(b"\\ufffd");
                i += 1;
                continue;
            }
            if r == '\u{2028}' || r == '\u{2029}' {
                self.b.extend_from_slice(b"\\u202");
                self.b.push(HEX[(r as u32 & 0xf) as usize]);
                i += size;
                continue;
            }
            self.b.extend_from_slice(&s[i..i + size]);
            i += size;
        }
        self.b.push(b'"');
    }

    pub fn str(&mut self, s: &str) {
        self.str_bytes(s.as_bytes());
    }

    /// A json.RawMessage: compacted, with HTML escaping when the writer escapes.
    pub fn raw(&mut self, raw: &[u8]) {
        compact_into(&mut self.b, raw, self.html);
    }

    pub fn i64(&mut self, n: i64) {
        let _ = write!(StrW(&mut self.b), "{n}");
    }

    pub fn f64(&mut self, f: f64) {
        self.put(&go_json_float(f));
    }

    pub fn boolean(&mut self, v: bool) {
        self.put(if v { "true" } else { "false" });
    }

    pub fn null(&mut self) {
        self.put("null");
    }

    pub fn opt_str(&mut self, s: &Option<String>) {
        match s {
            Some(s) => self.str(s),
            None => self.null(),
        }
    }

    pub fn opt_i64(&mut self, n: &Option<i64>) {
        match n {
            Some(n) => self.i64(*n),
            None => self.null(),
        }
    }

    pub fn opt_bool(&mut self, v: &Option<bool>) {
        match v {
            Some(v) => self.boolean(*v),
            None => self.null(),
        }
    }

    /// `"key":` with a comma before every key but the object's first.
    pub fn key(&mut self, first: &mut bool, k: &str) {
        if !*first {
            self.b.push(b',');
        }
        *first = false;
        self.str(k);
        self.b.push(b':');
    }
}

struct StrW<'a>(&'a mut Vec<u8>);

impl std::fmt::Write for StrW<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

/// Go's appendCompact: insignificant whitespace dropped; with `escape`, < > & and U+2028,
/// U+2029 written as \u escapes. `raw` is valid JSON.
pub fn compact_into(out: &mut Vec<u8>, raw: &[u8], escape: bool) {
    let mut in_string = false;
    let mut esc = false;
    let mut i = 0;
    while i < raw.len() {
        let c = raw[i];
        if escape && (c == b'<' || c == b'>' || c == b'&') {
            out.extend_from_slice(b"\\u00");
            out.push(HEX[(c >> 4) as usize]);
            out.push(HEX[(c & 0xf) as usize]);
            i += 1;
            continue;
        }
        if escape && c == 0xe2 && i + 2 < raw.len() && raw[i + 1] == 0x80 && raw[i + 2] & !1 == 0xa8
        {
            out.extend_from_slice(b"\\u202");
            out.push(HEX[(raw[i + 2] & 0xf) as usize]);
            i += 3;
            continue;
        }
        if in_string {
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_string = false;
            }
            out.push(c);
        } else if c == b'"' {
            in_string = true;
            out.push(c);
        } else if !is_space(c) {
            out.push(c);
        }
        i += 1;
    }
}

/// Go's json encoding of a float64: shortest digits, %f between 1e-6 and 1e21, else %e
/// with the exponent's leading zero dropped.
pub fn go_json_float(f: f64) -> String {
    if f.is_nan() || f.is_infinite() {
        return "null".to_string();
    }
    let abs = f.abs();
    if abs != 0.0 && !(1e-6..1e21).contains(&abs) {
        let (neg, digits, exp) = shortest(f);
        let mut s = String::new();
        if neg {
            s.push('-');
        }
        s.push_str(&digits[..1]);
        if digits.len() > 1 {
            s.push('.');
            s.push_str(&digits[1..]);
        }
        let _ = write!(s, "e{}{}", if exp < 0 { '-' } else { '+' }, exp.abs());
        return s;
    }
    fixed(f)
}

/// fmt's %v of a float64 (strconv's 'g' with the shortest digits): %e when the exponent is
/// below -4 or at least 6, the precision shortest 'g' decides by.
pub fn go_fmt_float(f: f64) -> String {
    if f.is_nan() {
        return "NaN".to_string();
    }
    if f.is_infinite() {
        return if f > 0.0 {
            "+Inf".to_string()
        } else {
            "-Inf".to_string()
        };
    }
    if f == 0.0 {
        return if f.is_sign_negative() {
            "-0".to_string()
        } else {
            "0".to_string()
        };
    }
    let (neg, digits, exp) = shortest(f);
    if !(-4..6).contains(&exp) {
        let mut s = String::new();
        if neg {
            s.push('-');
        }
        s.push_str(&digits[..1]);
        if digits.len() > 1 {
            s.push('.');
            s.push_str(&digits[1..]);
        }
        let _ = write!(s, "e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs());
        return s;
    }
    fixed(f)
}

/// The shortest round-trip digits of f and its decimal exponent (d.ddd × 10^exp).
fn shortest(f: f64) -> (bool, String, i32) {
    let e = format!("{:e}", f.abs());
    let (mant, exp) = e.split_once('e').unwrap();
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    (f.is_sign_negative(), digits, exp.parse().unwrap())
}

/// The shortest round-trip digits written without an exponent.
fn fixed(f: f64) -> String {
    if f == 0.0 {
        return if f.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    let (neg, digits, exp) = shortest(f);
    let mut s = String::new();
    if neg {
        s.push('-');
    }
    if exp < 0 {
        s.push_str("0.");
        for _ in 0..(-exp - 1) {
            s.push('0');
        }
        s.push_str(&digits);
    } else {
        let int_len = exp as usize + 1;
        if digits.len() <= int_len {
            s.push_str(&digits);
            for _ in 0..(int_len - digits.len()) {
                s.push('0');
            }
        } else {
            s.push_str(&digits[..int_len]);
            s.push('.');
            s.push_str(&digits[int_len..]);
        }
    }
    s
}

/// json.MarshalIndent's layout (Go's appendIndent, no prefix) of compact JSON.
pub fn indent(src: &[u8], ind: &str) -> Vec<u8> {
    let mut dst = Vec::with_capacity(src.len() * 2);
    let mut need_indent = false;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut esc = false;
    let newline = |dst: &mut Vec<u8>, depth: usize| {
        dst.push(b'\n');
        for _ in 0..depth {
            dst.extend_from_slice(ind.as_bytes());
        }
    };
    for &c in src {
        if in_string {
            dst.push(c);
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_string = false;
            }
            continue;
        }
        if is_space(c) {
            continue;
        }
        if need_indent && c != b']' && c != b'}' {
            need_indent = false;
            depth += 1;
            newline(&mut dst, depth);
        }
        match c {
            b'"' => {
                in_string = true;
                dst.push(c);
            }
            b'{' | b'[' => {
                need_indent = true;
                dst.push(c);
            }
            b',' => {
                dst.push(c);
                newline(&mut dst, depth);
            }
            b':' => {
                dst.push(c);
                dst.push(b' ');
            }
            b'}' | b']' => {
                if need_indent {
                    need_indent = false;
                } else {
                    depth -= 1;
                    newline(&mut dst, depth);
                }
                dst.push(c);
            }
            _ => dst.push(c),
        }
    }
    dst
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each expectation is what Go 1.26's encoding/json gave for the same input.
    #[test]
    fn syntax_errors_read_as_go_writes_them() {
        for (input, want) in [
            (
                &br#"{"a":01}"#[..],
                "invalid character '1' after object key:value pair",
            ),
            (
                b"{\"a\":\"\x01\"}",
                "invalid character '\\x01' in string literal",
            ),
            (
                b"{\"a\":tru}",
                "invalid character '}' in literal true (expecting 'e')",
            ),
            (b"{\"a\":1", "unexpected end of JSON input"),
            (
                b"\xc3",
                "invalid character '\u{c3}' looking for beginning of value",
            ),
            (
                b"tru",
                "invalid character ' ' in literal true (expecting 'e')",
            ),
            (b"", "unexpected end of JSON input"),
            (b"{} x", "invalid character 'x' after top-level value"),
            (
                b"[1,]",
                "invalid character ']' looking for beginning of value",
            ),
            (b"{\"a\" 1}", "invalid character '1' after object key"),
            (
                b"{1:2}",
                "invalid character '1' looking for beginning of object key string",
            ),
            (b"\"\\x\"", "invalid character 'x' in string escape code"),
            (
                b"1.",
                "invalid character ' ' after decimal point in numeric literal",
            ),
            (b"-", "invalid character ' ' in numeric literal"),
            (
                b"1e",
                "invalid character ' ' in exponent of numeric literal",
            ),
        ] {
            assert_eq!(
                validate(input).unwrap_err(),
                want,
                "{}",
                String::from_utf8_lossy(input)
            );
        }
        for ok in [
            &b"1"[..],
            b" {} ",
            b"[1, 2.5e3, \"x\", null, true, false]",
            b"-0.0",
        ] {
            validate(ok).unwrap();
        }
    }

    #[test]
    fn type_errors_name_go_types_and_paths() {
        let src = br#"{"context":{"floor":"x"}}"#;
        let v = parse(src).unwrap();
        let mut d = Dec::new(src);
        d.object(
            &v,
            "decisionRecord",
            "rundb.decisionRecord",
            &["context"],
            |d, _, v| {
                d.object(v, "", "struct {}", &["floor"], |d, _, v| {
                    let mut f = None;
                    d.opt_i64(v, &mut f);
                    assert_eq!(f, Some(0), "a mistyped value still allocates the pointer");
                });
            },
        );
        assert_eq!(
            d.finish().unwrap_err(),
            "json: cannot unmarshal string into Go struct field .context.floor of type int64"
        );

        let src = br#"{"context":{"floor":1.5}}"#;
        let v = parse(src).unwrap();
        let mut d = Dec::new(src);
        d.object(
            &v,
            "decisionRecord",
            "rundb.decisionRecord",
            &["context"],
            |d, _, v| {
                d.object(v, "", "struct {}", &["floor"], |d, _, v| {
                    d.opt_i64(v, &mut None)
                });
            },
        );
        assert_eq!(
            d.finish().unwrap_err(),
            "json: cannot unmarshal number 1.5 into Go struct field .context.floor of type int64"
        );

        let src = b"[1]";
        let v = parse(src).unwrap();
        let mut d = Dec::new(src);
        d.object(&v, "R", "main.R", &[], |_, _, _| {});
        assert_eq!(
            d.finish().unwrap_err(),
            "json: cannot unmarshal array into Go value of type main.R"
        );

        let src = br#"{"n":"abc"}"#;
        let v = parse(src).unwrap();
        let mut d = Dec::new(src);
        d.object(&v, "R", "main.R", &["n"], |d, _, v| {
            d.number(v, &mut String::new())
        });
        assert_eq!(
            d.finish().unwrap_err(),
            r#"json: invalid number literal, trying to unmarshal "\"abc\"" into Number"#
        );
    }

    #[test]
    fn keys_match_case_insensitively_and_the_last_wins() {
        let src = br#"{"Start_Time":1,"start_time":2,"START_TIME":3}"#;
        let v = parse(src).unwrap();
        let mut d = Dec::new(src);
        let mut st = None;
        d.object(&v, "", "", &["start_time"], |d, _, v| d.opt_i64(v, &mut st));
        assert_eq!(st, Some(3));
    }

    #[test]
    fn strings_decode_as_go_decodes_them() {
        let src = b"\"a\\ud83d\\ude00b\\ud800c\xe2\x82x\xff\"";
        let Kind::Str(s) = parse(src).unwrap().kind else {
            panic!()
        };
        assert_eq!(s, "a\u{1f600}b\u{fffd}c\u{fffd}\u{fffd}x\u{fffd}");
    }

    #[test]
    fn encoding_matches_go() {
        let mut w = W::new(true);
        w.str("a\u{8}b\u{c}c<>&\u{2028}\u{1}\u{7f}");
        w.b.push(b',');
        w.str_bytes(b"\xffx");
        assert_eq!(
            String::from_utf8(w.b).unwrap(),
            "\"a\\bb\\fc\\u003c\\u003e\\u0026\\u2028\\u0001\u{7f}\",\"\\ufffdx\""
        );
        for (f, json, fmt) in [
            (1.0, "1", "1"),
            (0.5, "0.5", "0.5"),
            (1e21, "1e+21", "1e+21"),
            (1e20, "100000000000000000000", "1e+20"),
            (1e-7, "1e-7", "1e-07"),
            (123456789.125, "123456789.125", "1.23456789125e+08"),
            (-0.0000012, "-0.0000012", "-1.2e-06"),
            (3.0e-6, "0.000003", "3e-06"),
        ] {
            assert_eq!(go_json_float(f), json);
            assert_eq!(go_fmt_float(f), fmt);
        }
    }

    #[test]
    fn decoder_reads_only_the_first_value() {
        assert_eq!(first_value(b"").unwrap_err(), "EOF");
        assert_eq!(first_value(b"  ").unwrap_err(), "EOF");
        assert_eq!(first_value(b"{\"a\":").unwrap_err(), "unexpected EOF");
        assert_eq!(first_value(b"{} trailing").unwrap(), b"{}");
        assert_eq!(first_value(b"12").unwrap(), b"12");
        assert_eq!(first_value(b"1x").unwrap(), b"1");
    }

    #[test]
    fn indent_matches_marshal_indent() {
        let out = indent(br#"{"a":[],"b":{},"c":[1,{"d":"x:,"}]}"#, "  ");
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "{\n  \"a\": [],\n  \"b\": {},\n  \"c\": [\n    1,\n    {\n      \"d\": \"x:,\"\n    }\n  ]\n}"
        );
    }
}
