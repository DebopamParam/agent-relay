//! Plain HTTP/1.1 over `std::net`, both ways: a client that sends exactly the headers it is
//! given (a test may need to lie about `Host`) and reads any response framing, and a small
//! threaded server for the stand-in providers and the dashboard fixture.

use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

// --- Client ---------------------------------------------------------------------------

/// A whole response.
#[derive(Debug, Default, Clone)]
pub struct Resp {
    /// 0 when the connection failed.
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Resp {
    /// The first value of a header (case-insensitive), or "".
    pub fn header(&self, name: &str) -> &str {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The `name=value` part of `Set-Cookie`.
    pub fn cookie(&self) -> String {
        self.header("set-cookie")
            .split(';')
            .next()
            .unwrap_or("")
            .to_string()
    }
}

/// A body to send.
pub enum Body<'a> {
    None,
    Json(&'a Value),
    Raw(&'a [u8]),
}

/// One request on its own connection. `Content-Type: application/json` is added unless the
/// headers name one; `Host` likewise. Headers are sent as given.
pub fn call(port: u16, method: &str, path: &str, body: Body, headers: &[(&str, &str)]) -> Resp {
    call_watch(port, method, path, body, headers, b"").0
}

/// `call`, and when `marker` first appeared in the raw response (for checks that an answer
/// streams rather than arriving all at once).
pub fn call_watch(
    port: u16,
    method: &str,
    path: &str,
    body: Body,
    headers: &[(&str, &str)],
    marker: &[u8],
) -> (Resp, Option<Duration>) {
    let began = Instant::now();
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else {
        return (Resp::default(), None);
    };
    s.set_read_timeout(Some(Duration::from_secs(120))).ok();
    let owned;
    let raw: &[u8] = match body {
        Body::None => b"",
        Body::Json(v) => {
            owned = v.to_string().into_bytes();
            &owned
        }
        Body::Raw(b) => b,
    };
    let has = |name: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
    let mut head = format!("{method} {path} HTTP/1.1\r\n");
    if !has("host") {
        head.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    }
    if !has("content-type") {
        head.push_str("Content-Type: application/json\r\n");
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n",
        raw.len()
    ));
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    if s.write_all(head.as_bytes()).is_err() || s.write_all(raw).is_err() {
        return (Resp::default(), None);
    }
    let mut got = Vec::new();
    let mut seen = None;
    let mut buf = [0u8; 16384];
    loop {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                got.extend_from_slice(&buf[..n]);
                if seen.is_none()
                    && !marker.is_empty()
                    && got.windows(marker.len()).any(|w| w == marker)
                {
                    seen = Some(began.elapsed());
                }
                if complete(&got) {
                    break;
                }
            }
        }
    }
    (parse(&got), seen)
}

/// Whether a raw response is whole (by Content-Length, or the last chunk); a body framed by
/// the connection's end is whole when the server closes.
fn complete(raw: &[u8]) -> bool {
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&raw[..split]).to_ascii_lowercase();
    let body = &raw[split + 4..];
    if head.contains("transfer-encoding: chunked") {
        return body.ends_with(b"0\r\n\r\n");
    }
    for line in head.lines() {
        if let Some(n) = line.strip_prefix("content-length:") {
            return n.trim().parse::<usize>().is_ok_and(|n| body.len() >= n);
        }
    }
    let status = head.split(' ').nth(1).unwrap_or("");
    status == "204" || status == "304" || status.starts_with('1')
}

fn parse(raw: &[u8]) -> Resp {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let mut body = raw.get(split + 4..).unwrap_or(&[]).to_vec();
    let chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.eq_ignore_ascii_case("chunked")
    });
    if chunked {
        body = dechunk(&body);
    }
    Resp {
        status,
        headers,
        body,
    }
}

pub fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(eol) = raw.windows(2).position(|w| w == b"\r\n") else {
            return out;
        };
        let size = std::str::from_utf8(&raw[..eol])
            .ok()
            .and_then(|s| usize::from_str_radix(s.split(';').next().unwrap_or("").trim(), 16).ok())
            .unwrap_or(0);
        if size == 0 || raw.len() < eol + 2 + size {
            return out;
        }
        out.extend_from_slice(&raw[eol + 2..eol + 2 + size]);
        raw = &raw[(eol + 4 + size).min(raw.len())..];
    }
}

/// A response that stays open: its status, headers, and the reader past the head.
pub type Open = (u16, Vec<(String, String)>, BufReader<TcpStream>);

/// A response that stays open (an event stream).
pub fn open_stream(port: u16, path: &str, headers: &[(&str, &str)]) -> Option<Open> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let mut head = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).ok()?;
    let mut r = BufReader::new(s);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let status = line.split(' ').nth(1)?.parse().ok()?;
    let mut headers = Vec::new();
    loop {
        line.clear();
        r.read_line(&mut line).ok()?;
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    Some((status, headers, r))
}

// --- Server ---------------------------------------------------------------------------

/// One request, read whole.
pub struct Request {
    pub method: String,
    /// The target as sent: path and query.
    pub target: String,
    /// Header names as sent, in order.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The target up to `?`.
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("")
    }
}

/// Where a handler writes its answer. The connection closes after it.
pub struct Responder {
    stream: TcpStream,
    started: bool,
}

impl Responder {
    /// The status line and headers; the body follows with `write`, framed by the close.
    pub fn head(&mut self, status: u16, headers: &[(&str, &str)]) -> std::io::Result<()> {
        self.started = true;
        let mut h = format!("HTTP/1.1 {status} {}\r\n", reason(status));
        for (k, v) in headers {
            h.push_str(&format!("{k}: {v}\r\n"));
        }
        h.push_str("Connection: close\r\n\r\n");
        self.stream.write_all(h.as_bytes())
    }

    pub fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.stream.write_all(data)?;
        self.stream.flush()
    }

    /// A whole answer with `Content-Length`.
    pub fn send(&mut self, status: u16, headers: &[(&str, &str)], body: &[u8]) {
        let len = body.len().to_string();
        let mut all: Vec<(&str, &str)> = headers.to_vec();
        if status != 204 {
            all.push(("Content-Length", &len));
        }
        if self.head(status, &all).is_ok() {
            let _ = self.write(body);
        }
    }

    pub fn json(&mut self, status: u16, headers: &[(&str, &str)], body: &Value) {
        let mut all: Vec<(&str, &str)> = vec![("Content-Type", "application/json")];
        all.extend_from_slice(headers);
        self.send(status, &all, body.to_string().as_bytes());
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        _ => "Status",
    }
}

pub type Handler = dyn Fn(Request, &mut Responder) + Send + Sync;

/// Serves on `host:port`, a thread per connection, one request per connection. Returns the
/// bound port (0 asks the system for one). The server runs until the process ends.
pub fn serve(host: &str, port: u16, handler: Arc<Handler>) -> std::io::Result<u16> {
    let listener = TcpListener::bind((host, port))?;
    let port = listener.local_addr()?.port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let handler = handler.clone();
            std::thread::spawn(move || {
                if let Some((req, stream)) = read_request(stream) {
                    let mut out = Responder {
                        stream,
                        started: false,
                    };
                    handler(req, &mut out);
                    if !out.started {
                        out.send(500, &[], b"");
                    }
                    let _ = out.stream.shutdown(std::net::Shutdown::Both);
                }
            });
        }
    });
    Ok(port)
}

fn read_request(stream: TcpStream) -> Option<(Request, TcpStream)> {
    stream.set_read_timeout(Some(Duration::from_secs(60))).ok();
    let mut r = BufReader::new(stream);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let mut headers = Vec::new();
    loop {
        line.clear();
        r.read_line(&mut line).ok()?;
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let len: usize = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.eq_ignore_ascii_case("chunked")
    });
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).ok()?;
    if chunked {
        body = read_chunked(&mut r)?;
    }
    let stream = r.into_inner();
    Some((
        Request {
            method,
            target,
            headers,
            body,
        },
        stream,
    ))
}

fn read_chunked(r: &mut BufReader<TcpStream>) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        r.read_line(&mut line).ok()?;
        let size = usize::from_str_radix(line.trim().split(';').next()?, 16).ok()?;
        if size == 0 {
            line.clear();
            r.read_line(&mut line).ok()?;
            return Some(out);
        }
        let mut chunk = vec![0u8; size + 2];
        r.read_exact(&mut chunk).ok()?;
        out.extend_from_slice(&chunk[..size]);
    }
}

/// `GET` a JSON document (null when it is not one).
pub fn get_json(port: u16, path: &str, headers: &[(&str, &str)]) -> Value {
    call(port, "GET", path, Body::None, headers).json()
}
