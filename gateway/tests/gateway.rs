//! The gateway binary over real sockets: enrollment, signature refusal, the login lockout,
//! the state file across a restart, the dashboard event stream, and a consumer that hangs up.
//!
//! Each test starts its own `relay-gateway` on a free loopback port with a throwaway data
//! directory, and talks plain HTTP/1.1 to it.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ADMIN: &str = "test-admin-token-0123456789";

struct Gateway {
    child: Child,
    port: u16,
    data: PathBuf,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("a free port")
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "relay-gateway-test-{name}-{}-{}",
        std::process::id(),
        protocol::token_hex(4)
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

impl Gateway {
    fn start(name: &str) -> Gateway {
        Gateway::start_in(scratch(name).join("data"))
    }

    fn start_in(data: PathBuf) -> Gateway {
        let port = free_port();
        let child = Command::new(env!("CARGO_BIN_EXE_relay-gateway"))
            .env("RELAY_ADMIN_TOKEN", ADMIN)
            .env("RELAY_PORT", port.to_string())
            .env("RELAY_DATA", &data)
            .stdout(Stdio::null())
            .spawn()
            .expect("gateway starts");
        let gw = Gateway { child, port, data };
        let until = Instant::now() + Duration::from_secs(10);
        while gw.call("GET", "/health", None, &[]).0 != 200 {
            assert!(Instant::now() < until, "gateway did not come up");
            std::thread::sleep(Duration::from_millis(50));
        }
        gw
    }

    fn connect(&self) -> TcpStream {
        let s = TcpStream::connect(("127.0.0.1", self.port)).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(30))).ok();
        s
    }

    /// One request; returns (status, headers, body).
    fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        headers: &[(&str, String)],
    ) -> (u16, String, Vec<u8>) {
        let Ok(mut s) = TcpStream::connect(("127.0.0.1", self.port)) else {
            return (0, String::new(), Vec::new());
        };
        s.set_read_timeout(Some(Duration::from_secs(30))).ok();
        let body = body.unwrap_or(b"");
        let mut head = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(body).unwrap();
        let mut raw = Vec::new();
        let _ = s.read_to_end(&mut raw);
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap_or(raw.len());
        let head = String::from_utf8_lossy(&raw[..split]).to_string();
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let mut rest = raw.get(split + 4..).unwrap_or(&[]).to_vec();
        if head
            .to_ascii_lowercase()
            .contains("transfer-encoding: chunked")
        {
            rest = dechunk(&rest);
        }
        (status, head, rest)
    }

    fn json(&self, method: &str, path: &str, payload: Value, cookie: &str) -> (u16, Value) {
        let body = payload.to_string();
        let mut headers = vec![("Content-Type", "application/json".to_string())];
        if !cookie.is_empty() {
            headers.push(("Cookie", cookie.to_string()));
        }
        let (status, _, body) = self.call(method, path, Some(body.as_bytes()), &headers);
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    fn login(&self) -> String {
        let (status, head, _) = self.call(
            "POST",
            "/api/login",
            Some(json!({"token": ADMIN}).to_string().as_bytes()),
            &[("Content-Type", "application/json".into())],
        );
        assert_eq!(status, 204);
        let line = head
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("set-cookie:"))
            .expect("a cookie");
        line.split_once(':')
            .unwrap()
            .1
            .trim()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    fn state(&self, cookie: &str) -> Value {
        let (status, _, body) = self.call("GET", "/api/state", None, &[("Cookie", cookie.into())]);
        assert_eq!(status, 200);
        serde_json::from_slice(&body).unwrap()
    }
}

fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(eol) = raw.windows(2).position(|w| w == b"\r\n") else {
            return out;
        };
        let size = usize::from_str_radix(std::str::from_utf8(&raw[..eol]).unwrap().trim(), 16)
            .unwrap_or(0);
        if size == 0 || raw.len() < eol + 2 + size {
            return out;
        }
        out.extend_from_slice(&raw[eol + 2..eol + 2 + size]);
        raw = &raw[(eol + 4 + size).min(raw.len())..];
    }
}

/// A consumer with an enrolled device: (consumer id, device id, secret).
fn enrolled(gw: &Gateway, cookie: &str) -> (String, String, String) {
    let (status, made) = gw.json("POST", "/api/consumers", json!({"name": "Desk"}), cookie);
    assert_eq!(status, 201);
    let token = made["token"].as_str().unwrap().to_string();
    let (status, got) = gw.json("POST", "/v1/enroll", json!({"token": token}), "");
    assert_eq!(status, 200, "{got}");
    (
        got["id"].as_str().unwrap().into(),
        got["device_id"].as_str().unwrap().into(),
        got["secret"].as_str().unwrap().into(),
    )
}

fn signed(device: &str, secret: &str, path: &str, body: &[u8]) -> Vec<(&'static str, String)> {
    let stamp = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs())
    .to_string();
    let nonce = protocol::token_hex(8);
    let signature = protocol::v1::sign(secret, "POST", path, &stamp, &nonce, body);
    vec![
        ("X-Relay-Device", device.to_string()),
        ("X-Relay-Time", stamp),
        ("X-Relay-Nonce", nonce),
        ("X-Relay-Signature", signature),
        ("Content-Type", "application/json".into()),
        ("originator", "codex_exec".into()),
        ("User-Agent", "codex_exec/0.164.0 (test)".into()),
        ("session_id", "s-1".into()),
    ]
}

const CODEX_BODY: &[u8] = br#"{"model":"gpt-5","instructions":"x","input":[],"stream":true}"#;

#[test]
fn a_setup_key_enrolls_one_device_once() {
    let gw = Gateway::start("enroll");
    let cookie = gw.login();
    let (status, made) = gw.json("POST", "/api/consumers", json!({"name": "Desk"}), &cookie);
    assert_eq!(status, 201);
    let token = made["token"].as_str().unwrap();
    assert!(token.starts_with("csm_"));
    assert_eq!(made["commands"].as_array().unwrap().len(), 4);

    let (status, got) = gw.json("POST", "/v1/enroll", json!({"token": token}), "");
    assert_eq!(status, 200);
    assert_eq!(got["consumer"], "Desk");
    assert!(got["device_id"].as_str().unwrap().starts_with("dev_"));

    let (status, again) = gw.json("POST", "/v1/enroll", json!({"token": token}), "");
    assert_eq!(status, 409);
    assert_eq!(again["error"]["type"], "invalid_api_key");
    let (status, _) = gw.json("POST", "/v1/enroll", json!({"token": "csm_nope"}), "");
    assert_eq!(status, 401);

    let state = gw.state(&cookie);
    let consumer = &state["consumers"][0];
    assert_eq!(consumer["device"]["id"], got["device_id"]);
    assert_eq!(consumer["flags"][0]["kind"], "reused_key");
    assert!(!state.to_string().contains(got["secret"].as_str().unwrap()));
}

#[test]
fn unsigned_and_forged_requests_are_refused() {
    let gw = Gateway::start("signature");
    let cookie = gw.login();
    let (_, device, secret) = enrolled(&gw, &cookie);

    let (status, _, body) = gw.call(
        "POST",
        "/v1/responses",
        Some(CODEX_BODY),
        &[("Content-Type", "application/json".into())],
    );
    assert_eq!(status, 401);
    let err: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(err["error"]["type"], "invalid_api_key");

    let mut headers = signed(&device, &secret, "/v1/responses", CODEX_BODY);
    headers[3].1 = "0".repeat(64); // a forged signature
    let (status, _, _) = gw.call("POST", "/v1/responses", Some(CODEX_BODY), &headers);
    assert_eq!(status, 401);

    // A good signature over another body does not carry over.
    let headers = signed(&device, &secret, "/v1/responses", b"{}");
    let (status, _, _) = gw.call("POST", "/v1/responses", Some(CODEX_BODY), &headers);
    assert_eq!(status, 401);

    let state = gw.state(&cookie);
    assert_eq!(state["consumers"][0]["flags"][0]["kind"], "bad_signature");

    // A correct one passes the checks and finds no donor.
    let headers = signed(&device, &secret, "/v1/responses", CODEX_BODY);
    let (status, _, body) = gw.call("POST", "/v1/responses", Some(CODEX_BODY), &headers);
    assert_eq!(status, 429, "{}", String::from_utf8_lossy(&body));
    // The same nonce again is a replay.
    let (status, _, _) = gw.call("POST", "/v1/responses", Some(CODEX_BODY), &headers);
    assert_eq!(status, 401);
}

#[test]
fn wrong_admin_tokens_lock_the_address_out() {
    let gw = Gateway::start("lockout");
    let wrong = json!({"token": "wrong-token-0123456789"});
    std::thread::scope(|s| {
        let tries: Vec<_> = (0..10)
            .map(|_| s.spawn(|| gw.json("POST", "/api/login", wrong.clone(), "").0))
            .collect();
        for t in tries {
            assert_eq!(t.join().unwrap(), 401);
        }
    });
    let (status, body) = gw.json("POST", "/api/login", json!({"token": ADMIN}), "");
    assert_eq!(status, 429);
    assert_eq!(
        body["error"]["message"],
        "Too many wrong tokens from this address. Try again later."
    );
    // The admin API itself still needs a login, and JSON.
    let (status, _) = gw.json("GET", "/api/state", Value::Null, "");
    assert_eq!(status, 401);
}

#[test]
fn the_state_file_survives_a_restart() {
    let gw = Gateway::start("state");
    let cookie = gw.login();
    let (status, _) = gw.json(
        "POST",
        "/api/donors",
        json!({"name": "Box", "shares": {"codex": {"5h": 40, "week": 60}}}),
        &cookie,
    );
    assert_eq!(status, 201);
    let (_, made) = gw.json(
        "POST",
        "/api/consumers",
        json!({"name": "Desk", "budget": {"parallel": 3}}),
        &cookie,
    );
    let id = made["consumer"]["id"].as_str().unwrap().to_string();
    let (status, _) = gw.json(
        "POST",
        &format!("/api/consumers/{id}/limits"),
        json!({"budget": {"hour": 10, "day": 20}}),
        &cookie,
    );
    assert_eq!(status, 200);
    let before = gw.state(&cookie);

    let path = gw.data.join("state.json");
    use std::os::unix::fs::PermissionsExt as _;
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(!saved.to_string().contains(made["token"].as_str().unwrap()));

    let data = gw.data.clone();
    drop(gw);
    let gw = Gateway::start_in(data);
    let cookie = gw.login();
    let after = gw.state(&cookie);
    for key in ["donors", "consumers", "totals"] {
        assert_eq!(before[key], after[key], "{key} changed across the restart");
    }
    assert_eq!(
        after["consumers"][0]["budget"],
        json!({"hour": 10, "day": 20, "parallel": 3})
    );
}

#[test]
fn the_event_stream_says_hello_and_pings_every_15_s() {
    let gw = Gateway::start("events");
    let cookie = gw.login();
    let mut s = gw.connect();
    write!(
        s,
        "GET /api/events HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\n\r\n"
    )
    .unwrap();
    let mut r = BufReader::new(s);
    let mut lines = Vec::new();
    let begun = Instant::now();
    let mut ping_after = None;
    let mut line = String::new();
    while begun.elapsed() < Duration::from_secs(25) {
        line.clear();
        if r.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if line.starts_with(": ping") {
            ping_after = Some(begun.elapsed());
            break;
        }
        lines.push(line.clone());
    }
    let text = lines.concat();
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(text
        .to_ascii_lowercase()
        .contains("content-type: text/event-stream"));
    assert!(text.contains("event: hello\n"), "{text}");
    let ping = ping_after.expect("a ping within 25 s");
    assert!(ping <= Duration::from_secs(16), "first ping after {ping:?}");

    // Without a login there is no stream.
    let (status, _, _) = gw.call("GET", "/api/events", None, &[]);
    assert_eq!(status, 401);
}

#[test]
fn a_consumer_that_hangs_up_while_queued_is_counted_as_gone() {
    let gw = Gateway::start("gone");
    let cookie = gw.login();
    let (_, donor) = gw.json(
        "POST",
        "/api/donors",
        json!({"name": "Box", "shares": {"codex": {"5h": 50, "week": 50}}}),
        &cookie,
    );
    let key = donor["token"].as_str().unwrap().to_string();
    // The donor says it is alive but never polls, so the request waits on it.
    let (status, _, _) = gw.call(
        "POST",
        "/donor/heartbeat",
        Some(b""),
        &[
            ("Authorization", format!("Bearer {key}")),
            ("X-Donor-Logins", "codex".into()),
        ],
    );
    assert_eq!(status, 200);
    let (_, device, secret) = enrolled(&gw, &cookie);
    let headers = signed(&device, &secret, "/v1/responses", CODEX_BODY);
    let mut s = gw.connect();
    let mut head = format!(
        "POST /v1/responses HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n",
        CODEX_BODY.len()
    );
    for (k, v) in &headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    s.write_all(head.as_bytes()).unwrap();
    s.write_all(b"\r\n").unwrap();
    s.write_all(CODEX_BODY).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while gw.state(&cookie)["donors"][0]["queued"] != 1 {
        assert!(
            Instant::now() < until,
            "request was not queued on the donor"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(s);
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let state = gw.state(&cookie);
        if let Some(event) = state["recent"].as_array().and_then(|r| r.first()) {
            assert_eq!(event["phase"], "failed");
            assert_eq!(event["status"], 499);
            assert_eq!(event["reason"], "Client went away");
            assert_eq!(state["consumers"][0]["active"], 0);
            assert_eq!(state["donors"][0]["queued"], 0);
            break;
        }
        assert!(Instant::now() < until, "the hang-up was not noticed");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A Codex donor that has said it is alive: its key.
fn live_donor(gw: &Gateway, cookie: &str) -> String {
    let (status, donor) = gw.json(
        "POST",
        "/api/donors",
        json!({"name": "Box", "shares": {"codex": {"5h": 50, "week": 50}}}),
        cookie,
    );
    assert_eq!(status, 201);
    let key = donor["token"].as_str().unwrap().to_string();
    beat(gw, &key);
    key
}

fn beat(gw: &Gateway, key: &str) {
    let (status, _, _) = gw.call(
        "POST",
        "/donor/heartbeat",
        Some(b""),
        &[
            ("Authorization", format!("Bearer {key}")),
            ("X-Donor-Logins", "codex".into()),
        ],
    );
    assert_eq!(status, 200);
}

/// Posts one result part as the donor would; returns the status.
fn result_part(
    gw: &Gateway,
    key: &str,
    job: &str,
    part: u32,
    more: bool,
    extra: &[(&str, String)],
    body: &[u8],
) -> u16 {
    let mut headers = vec![
        ("Authorization", format!("Bearer {key}")),
        ("X-Result-Part", part.to_string()),
        ("X-Result-More", if more { "1" } else { "0" }.to_string()),
    ];
    headers.extend(extra.iter().cloned());
    gw.call(
        "POST",
        &format!("/donor/result/{job}"),
        Some(body),
        &headers,
    )
    .0
}

#[test]
fn a_quiet_stream_gets_keep_alive_comments_between_events() {
    let gw = Gateway::start("keepalive");
    let cookie = gw.login();
    let key = live_donor(&gw, &cookie);
    let (_, device, secret) = enrolled(&gw, &cookie);
    let headers = signed(&device, &secret, "/v1/responses", CODEX_BODY);
    let mut s = gw.connect();
    s.set_read_timeout(Some(Duration::from_secs(60))).ok();
    let mut head = format!(
        "POST /v1/responses HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n",
        CODEX_BODY.len()
    );
    for (k, v) in &headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).unwrap();
    s.write_all(CODEX_BODY).unwrap();

    let (status, _, job) = gw.call(
        "GET",
        "/donor/poll",
        None,
        &[("Authorization", format!("Bearer {key}"))],
    );
    assert_eq!(status, 200);
    let job: Value = serde_json::from_slice(&job).unwrap();
    let id = job["id"].as_str().unwrap().to_string();
    assert_eq!(job["path"], "/responses");
    let meta = json!({"Content-Type": "text/event-stream"}).to_string();
    let first = b"event: response.created\ndata: {}\n\n";
    let extra = [
        ("X-Upstream-Status", "200".to_string()),
        ("X-Upstream-Meta", meta),
    ];
    assert_eq!(result_part(&gw, &key, &id, 0, true, &extra, first), 204);

    // The donor stays alive but sends nothing for a while.
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut seen = Vec::new();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                beat(&gw, &key);
                std::thread::sleep(Duration::from_secs(3));
            }
        });
        let begun = Instant::now();
        let mut buf = [0u8; 4096];
        while begun.elapsed() < Duration::from_secs(45) {
            let n = s.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            seen.extend_from_slice(&buf[..n]);
            if seen.windows(13).any(|w| w == b": keep-alive\n") {
                break;
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let text = String::from_utf8_lossy(&seen).to_string();
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(text.contains("event: response.created"), "{text}");
    assert!(text.contains(": keep-alive\n\n"), "no keep-alive in {text}");

    let last = b"event: response.completed\ndata: {\"response\":{\"usage\":{\"input_tokens\":5,\"output_tokens\":2}}}\n\n";
    assert_eq!(result_part(&gw, &key, &id, 1, false, &[], last), 204);
    let mut rest = Vec::new();
    let _ = s.read_to_end(&mut rest);
    let rest = String::from_utf8_lossy(&rest).to_string();
    assert!(
        rest.contains("response.completed") && rest.ends_with("0\r\n\r\n"),
        "{rest}"
    );
    let state = gw.state(&cookie);
    assert_eq!(state["recent"][0]["phase"], "done");
    assert_eq!(state["totals"]["input_tokens"], 5);
}
