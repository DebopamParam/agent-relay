//! Strict JSON for request bodies, with Python's semantics where the gateway depends on them.
//!
//! server.py parses a body with `json.loads(body, object_pairs_hook=_unique_keys)` and forwards
//! `json.dumps(parsed, allow_nan=False, separators=(",", ":"))`. This module reproduces both,
//! so the provider receives the same bytes from the Rust gateway as from the Python one:
//!
//! - objects keep insertion order and refuse duplicate keys at any depth (after unescaping,
//!   so `"a"` and `"a"` are the same key);
//! - `NaN`, `Infinity` and numbers that overflow to infinity are refused;
//! - integers keep every digit (Python ints are unbounded), up to Python's 4300-digit limit;
//! - floats re-encode as Python's `repr` (`1e-05`, `1e+16`, `100.0`);
//! - strings re-encode with `ensure_ascii`: every non-ASCII character as `\uXXXX`.
//!
//! Intentional differences from Python, all refusals of bodies no agent sends: nesting deeper
//! than [`MAX_DEPTH`], lone UTF-16 surrogates (`"\ud800"`), and UTF-16/UTF-32 encoded bodies.
//! A UTF-8 byte order mark is accepted and dropped, as Python does.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fmt::Write as _;
use thiserror::Error;

/// Deepest nesting of arrays and objects accepted. Python's limit is its recursion limit
/// (about 1000); agent bodies stay far below this.
pub const MAX_DEPTH: usize = 256;
/// Longest integer accepted, as Python's `sys.get_int_max_str_digits()`.
pub const MAX_INT_DIGITS: usize = 4300;

/// Why a body is not acceptable JSON. Carries a position only, never body content.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum JsonError {
    #[error("invalid JSON at byte {0}")]
    Syntax(usize),
    #[error("duplicate key at byte {0}")]
    DuplicateKey(usize),
    #[error("non-finite number at byte {0}")]
    NonFinite(usize),
    #[error("nesting deeper than {MAX_DEPTH}")]
    TooDeep,
    #[error("body is not UTF-8")]
    Encoding,
    #[error("integer too long at byte {0}")]
    IntTooLong(usize),
    #[error("lone surrogate at byte {0}")]
    LoneSurrogate(usize),
}

/// A Python int, kept as canonical decimal text: optional `-`, no leading zeros, never `-0`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Int(String);

impl Int {
    pub fn from_i64(v: i64) -> Int {
        Int(v.to_string())
    }

    pub fn from_u64(v: u64) -> Int {
        Int(v.to_string())
    }

    fn from_json_digits(text: &str) -> Int {
        // JSON grammar already forbids leading zeros; only "-0" needs care.
        if text == "-0" {
            Int("0".into())
        } else {
            Int(text.to_string())
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_negative(&self) -> bool {
        self.0.starts_with('-')
    }

    pub fn to_i64(&self) -> Option<i64> {
        self.0.parse().ok()
    }

    fn magnitude(&self) -> &str {
        self.0.trim_start_matches('-')
    }

    /// self - 1, exactly.
    pub fn minus_one(&self) -> Int {
        if let Some(v) = self.to_i64().and_then(|v| v.checked_sub(1)) {
            return Int::from_i64(v);
        }
        if self.is_negative() {
            Int(format!("-{}", add_one(self.magnitude())))
        } else {
            Int(sub_one(self.magnitude()))
        }
    }
}

fn add_one(digits: &str) -> String {
    let mut out: Vec<u8> = digits.bytes().collect();
    let mut i = out.len();
    loop {
        if i == 0 {
            out.insert(0, b'1');
            break;
        }
        i -= 1;
        if out[i] == b'9' {
            out[i] = b'0';
        } else {
            out[i] += 1;
            break;
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

/// digits - 1 for digits >= 1.
fn sub_one(digits: &str) -> String {
    let mut out: Vec<u8> = digits.bytes().collect();
    let mut i = out.len();
    while i > 0 {
        i -= 1;
        if out[i] == b'0' {
            out[i] = b'9';
        } else {
            out[i] -= 1;
            break;
        }
    }
    let s = String::from_utf8(out).unwrap_or_default();
    let trimmed = s.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".into()
    } else {
        trimmed.to_string()
    }
}

impl Ord for Int {
    fn cmp(&self, other: &Int) -> Ordering {
        match (self.is_negative(), other.is_negative()) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (neg, _) => {
                let (a, b) = (self.magnitude(), other.magnitude());
                let mag = a.len().cmp(&b.len()).then_with(|| a.cmp(b));
                if neg {
                    mag.reverse()
                } else {
                    mag
                }
            }
        }
    }
}

impl PartialOrd for Int {
    fn partial_cmp(&self, other: &Int) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A parsed JSON value. Objects keep insertion order, as a Python dict does.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(Int),
    Float(f64),
    Str(String),
    Array(Vec<Json>),
    Object(Object),
}

/// An insertion-ordered JSON object with unique keys.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Object(Vec<(String, Json)>);

impl Object {
    pub fn new() -> Object {
        Object(Vec::new())
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Json> {
        self.0.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// `d[key] = value`: replaces in place, or appends a new key at the end.
    pub fn insert(&mut self, key: &str, value: Json) {
        match self.get_mut(key) {
            Some(slot) => *slot = value,
            None => self.0.push((key.to_string(), value)),
        }
    }

    /// `d.pop(key, None)`.
    pub fn remove(&mut self, key: &str) -> Option<Json> {
        let i = self.0.iter().position(|(k, _)| k == key)?;
        Some(self.0.remove(i).1)
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(k, _)| k.as_str())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Json)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Builds an object; a later duplicate key replaces the earlier value, keeping its place.
    pub fn from_pairs<I: IntoIterator<Item = (String, Json)>>(pairs: I) -> Object {
        let mut o = Object::new();
        for (k, v) in pairs {
            o.insert(&k, v);
        }
        o
    }
}

impl Json {
    pub fn as_object(&self) -> Option<&Object> {
        match self {
            Json::Object(o) => Some(o),
            _ => None,
        }
    }

    pub fn as_object_mut(&mut self) -> Option<&mut Object> {
        match self {
            Json::Object(o) => Some(o),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Json>> {
        match self {
            Json::Array(a) => Some(a),
            _ => None,
        }
    }

    /// Python truthiness: null, false, 0, 0.0, "", [] and {} are false.
    pub fn truthy(&self) -> bool {
        match self {
            Json::Null => false,
            Json::Bool(b) => *b,
            Json::Int(i) => i.as_str() != "0",
            Json::Float(f) => *f != 0.0,
            Json::Str(s) => !s.is_empty(),
            Json::Array(a) => !a.is_empty(),
            Json::Object(o) => !o.is_empty(),
        }
    }

    /// `isinstance(v, int)`: ints and booleans (a Python bool is an int).
    pub fn py_int(&self) -> Option<Int> {
        match self {
            Json::Int(i) => Some(i.clone()),
            Json::Bool(b) => Some(Int::from_i64(i64::from(*b))),
            _ => None,
        }
    }

    /// Python's `json.dumps(v, allow_nan=False, separators=(",", ":"))`.
    pub fn dumps(&self) -> String {
        let mut out = String::new();
        dump(self, &mut out, None);
        out
    }

    /// Python's `repr(v)` of the parsed value (`{'a': 1, 'b': [True, None]}`).
    pub fn py_repr(&self) -> String {
        let mut out = String::new();
        repr(self, &mut out);
        out
    }

    /// Python's `str(v)`: a string as itself, anything else as its repr.
    pub fn py_str(&self) -> String {
        match self {
            Json::Str(s) => s.clone(),
            other => other.py_repr(),
        }
    }
}

/// Parses one JSON value strictly. See the module docs for what is refused.
pub fn parse(bytes: &[u8]) -> Result<Json, JsonError> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).map_err(|_| JsonError::Encoding)?;
    let mut p = Parser {
        s: text.as_bytes(),
        text,
        i: 0,
    };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i != p.s.len() {
        return Err(JsonError::Syntax(p.i));
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a [u8],
    text: &'a str,
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn lit(&mut self, word: &[u8]) -> bool {
        if self.s[self.i..].starts_with(word) {
            self.i += word.len();
            true
        } else {
            false
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json, JsonError> {
        match self.peek() {
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            Some(b'"') => self.string().map(Json::Str),
            Some(b't') if self.lit(b"true") => Ok(Json::Bool(true)),
            Some(b'f') if self.lit(b"false") => Ok(Json::Bool(false)),
            Some(b'n') if self.lit(b"null") => Ok(Json::Null),
            // Python accepts these, then json.dumps(allow_nan=False) refuses them.
            Some(b'N') if self.s[self.i..].starts_with(b"NaN") => Err(JsonError::NonFinite(self.i)),
            Some(b'I') if self.s[self.i..].starts_with(b"Infinity") => {
                Err(JsonError::NonFinite(self.i))
            }
            Some(b'-') if self.s[self.i..].starts_with(b"-Infinity") => {
                Err(JsonError::NonFinite(self.i))
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(JsonError::Syntax(self.i)),
        }
    }

    fn object(&mut self, depth: usize) -> Result<Json, JsonError> {
        if depth > MAX_DEPTH {
            return Err(JsonError::TooDeep);
        }
        self.i += 1;
        let mut pairs: Vec<(String, Json)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Ok(Json::Object(Object(pairs)));
        }
        loop {
            self.ws();
            if self.peek() != Some(b'"') {
                return Err(JsonError::Syntax(self.i));
            }
            let at = self.i;
            let key = self.string()?;
            self.ws();
            if self.peek() != Some(b':') {
                return Err(JsonError::Syntax(self.i));
            }
            self.i += 1;
            self.ws();
            let v = self.value(depth)?;
            // Parsers disagree on which duplicate wins, so one could show the gateway one
            // model and the provider another.
            if !seen.insert(key.clone()) {
                return Err(JsonError::DuplicateKey(at));
            }
            pairs.push((key, v));
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(Json::Object(Object(pairs)));
                }
                _ => return Err(JsonError::Syntax(self.i)),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Json, JsonError> {
        if depth > MAX_DEPTH {
            return Err(JsonError::TooDeep);
        }
        self.i += 1;
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Ok(Json::Array(items));
        }
        loop {
            self.ws();
            items.push(self.value(depth)?);
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(Json::Array(items));
                }
                _ => return Err(JsonError::Syntax(self.i)),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, JsonError> {
        let h = self
            .s
            .get(self.i..self.i + 4)
            .ok_or(JsonError::Syntax(self.i))?;
        let mut v = 0u32;
        for &c in h {
            let d = (c as char).to_digit(16).ok_or(JsonError::Syntax(self.i))?;
            v = v * 16 + d;
        }
        self.i += 4;
        Ok(v)
    }

    fn string(&mut self) -> Result<String, JsonError> {
        self.i += 1;
        let mut out = String::new();
        loop {
            let start = self.i;
            while self.i < self.s.len() && !matches!(self.s[self.i], b'"' | b'\\' | 0..=0x1f) {
                self.i += 1;
            }
            out.push_str(&self.text[start..self.i]);
            match self.peek() {
                Some(b'"') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    let at = self.i;
                    self.i += 1;
                    let c = self.peek().ok_or(JsonError::Syntax(self.i))?;
                    self.i += 1;
                    match c {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let mut code = self.hex4()?;
                            if (0xd800..0xdc00).contains(&code) {
                                if self.s[self.i..].starts_with(b"\\u") {
                                    let save = self.i;
                                    self.i += 2;
                                    let low = self.hex4()?;
                                    if (0xdc00..0xe000).contains(&low) {
                                        code = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                                    } else {
                                        self.i = save;
                                        return Err(JsonError::LoneSurrogate(at));
                                    }
                                } else {
                                    return Err(JsonError::LoneSurrogate(at));
                                }
                            } else if (0xdc00..0xe000).contains(&code) {
                                return Err(JsonError::LoneSurrogate(at));
                            }
                            out.push(char::from_u32(code).ok_or(JsonError::Syntax(at))?);
                        }
                        _ => return Err(JsonError::Syntax(at)),
                    }
                }
                // Raw control characters, or the end of the input.
                _ => return Err(JsonError::Syntax(self.i)),
            }
        }
    }

    fn number(&mut self) -> Result<Json, JsonError> {
        let start = self.i;
        let digits = |p: &mut Self| {
            let s = p.i;
            while p.i < p.s.len() && p.s[p.i].is_ascii_digit() {
                p.i += 1;
            }
            p.i - s
        };
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                digits(self);
            }
            _ => return Err(JsonError::Syntax(self.i)),
        }
        let mut float = false;
        if self.peek() == Some(b'.') && self.s.get(self.i + 1).is_some_and(u8::is_ascii_digit) {
            self.i += 1;
            digits(self);
            float = true;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            let save = self.i;
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if digits(self) == 0 {
                // Python's number pattern stops before a bare "e"; what follows is extra data.
                self.i = save;
            } else {
                float = true;
            }
        }
        let text = &self.text[start..self.i];
        if !float {
            if text.trim_start_matches('-').len() > MAX_INT_DIGITS {
                return Err(JsonError::IntTooLong(start));
            }
            return Ok(Json::Int(Int::from_json_digits(text)));
        }
        let v: f64 = text.parse().map_err(|_| JsonError::Syntax(start))?;
        if !v.is_finite() {
            return Err(JsonError::NonFinite(start));
        }
        Ok(Json::Float(v))
    }
}

pub(crate) fn dump(v: &Json, out: &mut String, omit: Option<&str>) {
    match v {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Int(i) => out.push_str(i.as_str()),
        Json::Float(f) => out.push_str(&float_repr(*f)),
        Json::Str(s) => dump_str(s, out),
        Json::Array(items) => {
            out.push('[');
            for (n, item) in items.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                dump(item, out, omit);
            }
            out.push(']');
        }
        Json::Object(o) => {
            out.push('{');
            for (n, (k, item)) in o.iter().filter(|(k, _)| Some(*k) != omit).enumerate() {
                if n > 0 {
                    out.push(',');
                }
                dump_str(k, out);
                out.push(':');
                dump(item, out, omit);
            }
            out.push('}');
        }
    }
}

/// A JSON string as Python writes it with `ensure_ascii=True`.
pub(crate) fn dump_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            _ => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    let _ = write!(out, "\\u{:04x}", unit);
                }
            }
        }
    }
    out.push('"');
}

/// Python's `repr(float)` for a finite float: the shortest digits that round-trip, in fixed
/// notation when the decimal exponent is in -4..16, else as `1e-05` / `1.5e+16`.
pub fn float_repr(f: f64) -> String {
    if f == 0.0 {
        return if f.is_sign_negative() {
            "-0.0".into()
        } else {
            "0.0".into()
        };
    }
    let sci = format!("{:e}", f); // shortest round-trip digits: "-1.2345e-7"
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(m) => ("-", m),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let n = digits.len() as i32;
    let decpt = exp + 1;
    let body = if decpt <= -4 || decpt > 16 {
        let mut m = digits[..1].to_string();
        if n > 1 {
            m.push('.');
            m.push_str(&digits[1..]);
        }
        let e = decpt - 1;
        format!("{m}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
    } else if decpt <= 0 {
        format!("0.{}{}", "0".repeat((-decpt) as usize), digits)
    } else if decpt >= n {
        format!("{}{}.0", digits, "0".repeat((decpt - n) as usize))
    } else {
        format!(
            "{}.{}",
            &digits[..decpt as usize],
            &digits[decpt as usize..]
        )
    };
    format!("{sign}{body}")
}

fn repr(v: &Json, out: &mut String) {
    match v {
        Json::Null => out.push_str("None"),
        Json::Bool(true) => out.push_str("True"),
        Json::Bool(false) => out.push_str("False"),
        Json::Int(i) => out.push_str(i.as_str()),
        Json::Float(f) => out.push_str(&float_repr(*f)),
        Json::Str(s) => out.push_str(&py_repr_str(s)),
        Json::Array(items) => {
            out.push('[');
            for (n, item) in items.iter().enumerate() {
                if n > 0 {
                    out.push_str(", ");
                }
                repr(item, out);
            }
            out.push(']');
        }
        Json::Object(o) => {
            out.push('{');
            for (n, (k, item)) in o.0.iter().enumerate() {
                if n > 0 {
                    out.push_str(", ");
                }
                out.push_str(&py_repr_str(k));
                out.push_str(": ");
                repr(item, out);
            }
            out.push('}');
        }
    }
}

/// Python's `repr(str)`: single quotes unless the text has a single quote and no double one.
///
/// Non-ASCII characters are kept unless they are controls, separators or format characters
/// (an approximation of Python's Unicode `isprintable`, exact for ASCII).
pub fn py_repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            ' '..='~' => out.push(c),
            c if py_printable(c) => out.push(c),
            c => {
                let code = c as u32;
                let _ = if code < 0x100 {
                    write!(out, "\\x{code:02x}")
                } else if code < 0x10000 {
                    write!(out, "\\u{code:04x}")
                } else {
                    write!(out, "\\U{code:08x}")
                };
            }
        }
    }
    out.push(quote);
    out
}

fn py_printable(c: char) -> bool {
    let code = c as u32;
    !(code < 0x20
        || (0x7f..=0xa0).contains(&code)
        || code == 0xad
        || (0x2000..=0x200f).contains(&code)
        || (0x2028..=0x202f).contains(&code)
        || (0x205f..=0x206f).contains(&code)
        || code == 0x3000
        || code == 0xfeff
        || (0xfff9..=0xfffb).contains(&code)
        || (0xe000..=0xf8ff).contains(&code)
        || code >= 0xf0000)
}

/// The first `n` characters of `s`, as Python's `s[:n]`.
pub fn py_prefix(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_print_as_python_repr() {
        let cases = [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (-1.5e-7, "-1.5e-07"),
            (123456.789, "123456.789"),
            (1e100, "1e+100"),
            (-0.0, "-0.0"),
            (2.5e16, "2.5e+16"),
        ];
        for (f, want) in cases {
            assert_eq!(float_repr(f), want, "{f}");
        }
    }

    #[test]
    fn ints_keep_every_digit_and_decrement_exactly() {
        let big = Int("100000000000000000000000000000000000000000".into());
        assert_eq!(
            big.minus_one().as_str(),
            "99999999999999999999999999999999999999999"
        );
        let neg = Int("-99999999999999999999999999999".into());
        assert_eq!(neg.minus_one().as_str(), "-100000000000000000000000000000");
        assert_eq!(Int::from_i64(1).minus_one().as_str(), "0");
        assert!(Int::from_i64(-3) < Int::from_i64(2));
        assert!(Int::from_i64(-3) < Int::from_i64(-2));
        assert!(big > Int::from_i64(i64::MAX));
    }

    #[test]
    fn repr_matches_python() {
        let v = parse(br#"{"a": [1, true, null, 1.5, "it's"], "b": "x\ny"}"#).unwrap();
        assert_eq!(
            v.py_repr(),
            r#"{'a': [1, True, None, 1.5, "it's"], 'b': 'x\ny'}"#
        );
        assert_eq!(py_repr_str("a'b\"c"), r#"'a\'b"c'"#);
        assert_eq!(py_repr_str("caf\u{e9}\u{7}"), "'caf\u{e9}\\x07'");
    }
}
