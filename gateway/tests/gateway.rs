//! The gateway binary over real sockets: the retired v1 paths, the login lockout, the state
//! file across a restart, and the dashboard event stream. Also that the app window's copies of
//! the dashboard's shared scripts match them byte for byte.
//!
//! Each test starts its own `relay-gateway` on a free loopback port with a throwaway data
//! directory (removed afterwards unless the test failed), and talks plain HTTP/1.1 to it.

use protocol::handshake::DeviceKey;
use protocol::messages::JoinRequest;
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

/// A scratch directory, removed when dropped unless a test failed (then kept to look at).
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("a free port")
}

fn scratch(name: &str) -> Scratch {
    let dir = std::env::temp_dir().join(format!(
        "relay-gateway-test-{name}-{}-{}",
        std::process::id(),
        protocol::token_hex(4)
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    Scratch(dir)
}

impl Gateway {
    /// A gateway on a data folder inside `dir`.
    fn start(dir: &Scratch) -> Gateway {
        Gateway::start_in(dir.0.join("data"))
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
        // A refusing gateway (a locked-out address) may close before the body is written;
        // its answer is still read below.
        let _ = s.write_all(head.as_bytes()).and_then(|_| s.write_all(body));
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

/// Joins with a new device key; returns the join response.
fn join(gw: &Gateway, token: &str, name: &str) -> Value {
    let key = DeviceKey::generate();
    let req = JoinRequest {
        invite: token.into(),
        public_key: key.public_b64(),
        proof: key.sign_join(token),
        name: name.into(),
    };
    let (status, got) = gw.json("POST", "/v2/join", serde_json::to_value(&req).unwrap(), "");
    assert_eq!(status, 200, "{got}");
    got
}

fn invite(gw: &Gateway, cookie: &str, body: Value) -> String {
    let (status, made) = gw.json("POST", "/api/invites", body, cookie);
    assert_eq!(status, 201, "{made}");
    made["token"].as_str().unwrap().to_string()
}

#[test]
fn the_retired_v1_paths_answer_gone() {
    let dir = scratch("gone");
    let gw = Gateway::start(&dir);
    let cookie = gw.login();
    let json = [("Content-Type", "application/json".to_string())];
    for (method, path) in [
        ("GET", "/get/donor.py"),
        ("GET", "/get/consumer.py"),
        ("GET", "/donor/poll"),
        ("GET", "/v1/whoami"),
        ("POST", "/v1/enroll"),
        ("POST", "/v1/responses"),
        ("POST", "/anthropic/v1/messages?beta=true"),
        ("POST", "/donor/heartbeat"),
        ("POST", "/donor/result/req_0123456789abcdef"),
    ] {
        let (status, _, body) = gw.call(method, path, Some(b"{}"), &json);
        assert_eq!(status, 410, "{method} {path}");
        let body: Value = serde_json::from_slice(&body).unwrap();
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.contains("/get/app"), "{message}");
    }
    // The admin routes that made v1 keys are gone too.
    for path in [
        "/api/donors",
        "/api/consumers",
        "/api/consumers/csm_000000/reset",
    ] {
        let (status, _) = gw.json("POST", path, json!({"name": "Box"}), &cookie);
        assert_eq!(status, 404, "{path}");
    }
    let state = gw.state(&cookie);
    assert_eq!(state["donors"], json!([]));
    assert_eq!(state["consumers"], json!([]));
}

#[test]
fn wrong_admin_tokens_lock_the_address_out() {
    let dir = scratch("lockout");
    let gw = Gateway::start(&dir);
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
    let dir = scratch("state");
    let gw = Gateway::start(&dir);
    let cookie = gw.login();
    let box_invite = invite(
        &gw,
        &cookie,
        json!({"name": "Box", "person": "Sam", "shares": {"codex": {"5h": 40, "week": 60}}}),
    );
    join(&gw, &box_invite, "Box");
    let desk_invite = invite(
        &gw,
        &cookie,
        json!({"name": "Desk", "person": "Sam", "uses": true, "budget": {"parallel": 3}}),
    );
    let joined = join(&gw, &desk_invite, "Desk");
    let state = gw.state(&cookie);
    let id = state["consumers"][0]["id"].as_str().unwrap().to_string();
    let (status, _) = gw.json(
        "POST",
        &format!("/api/consumers/{id}/limits"),
        json!({"budget": {"hour": 10, "day": 20}}),
        &cookie,
    );
    assert_eq!(status, 200);
    let before = gw.state(&cookie);

    let path = gw.data.join("state.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let saved = String::from_utf8(std::fs::read(&path).unwrap()).unwrap();
    assert!(!saved.contains(&box_invite) && !saved.contains(&desk_invite));

    let data = gw.data.clone();
    drop(gw);
    let gw = Gateway::start_in(data);
    let cookie = gw.login();
    let after = gw.state(&cookie);
    for key in ["donors", "consumers", "totals"] {
        assert_eq!(before[key], after[key], "{key} changed across the restart");
    }
    assert_eq!(
        before["v2"]["devices"], after["v2"]["devices"],
        "devices changed across the restart"
    );
    assert_eq!(after["v2"]["devices"].as_array().unwrap().len(), 2);
    assert!(after["v2"]["devices"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["id"] == joined["device_id"]));
    assert_eq!(
        after["consumers"][0]["budget"],
        json!({"hour": 10, "day": 20, "parallel": 3})
    );
}

#[test]
fn the_event_stream_says_hello_and_pings_every_15_s() {
    let dir = scratch("events");
    let gw = Gateway::start(&dir);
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

/// The app's window loads copies of the dashboard's `preact.js` and `board.js` (no build step,
/// so the files are copied): they must stay byte-identical.
#[test]
fn the_app_window_shares_the_dashboards_scripts_byte_for_byte() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    for name in ["preact.js", "board.js"] {
        let web = std::fs::read(root.join("gateway/web").join(name)).unwrap();
        let app = std::fs::read(root.join("app/ui").join(name)).unwrap();
        assert!(
            web == app,
            "app/ui/{name} differs from gateway/web/{name}: copy it again"
        );
    }
}

#[test]
fn rejected_admin_mutations_preserve_state_and_session() {
    let dir = scratch("mutations");
    let gw = Gateway::start(&dir);
    let cookie = gw.login();
    invite(&gw, &cookie, json!({"name": "Test", "uses": true}));
    let invites = gw.state(&cookie)["v2"]["invites"].clone();
    let delete = format!("/api/invites/{}", invites[0]["id"].as_str().unwrap());
    let oversized = " ".repeat(65537);
    for (method, path, body) in [
        ("POST", "/api/pool-view", r#"{"on":true}"#),
        ("DELETE", delete.as_str(), "{}"),
        ("POST", "/api/logout", "{}"),
        ("POST", "/api/devices/missing/logs", "{}"),
        ("POST", "/api/test-error", "{}"),
    ] {
        let json = "application/json";
        for (media, header, value, payload, expected) in [
            (json, "Origin", "http://foreign.test", body, 403),
            (json, "Origin", "null", body, 403),
            (json, "Sec-Fetch-Site", "same-site", body, 403),
            (json, "Sec-Fetch-Site", "cross-site", body, 403),
            ("application/jsonp", "Origin", "http://127.0.0.1", body, 415),
            ("text/plain", "Origin", "http://127.0.0.1", body, 415),
            (json, "Origin", "http://127.0.0.1", oversized.as_str(), 413),
            (json, "Origin", "http://127.0.0.1", "{", 400),
            (json, "Origin", "http://127.0.0.1", "[]", 400),
        ] {
            let headers = [
                ("Cookie", cookie.clone()),
                ("Content-Type", media.into()),
                (header, value.into()),
            ];
            assert_eq!(
                gw.call(method, path, Some(payload.as_bytes()), &headers).0,
                expected,
                "{method} {path} {media} {value}"
            );
            let state = gw.state(&cookie);
            assert_eq!(state["v2"]["pool_view"], false);
            assert_eq!(state["v2"]["invites"], invites);
        }
    }
    let valid = [
        ("Cookie", cookie.clone()),
        ("Content-Type", "Application/JSON; charset=utf-8".into()),
        ("Origin", "http://127.0.0.1".into()),
        ("Sec-Fetch-Site", "same-origin".into()),
    ];
    assert_eq!(gw.call("DELETE", &delete, Some(b"{}"), &valid).0, 204);
    assert_eq!(gw.call("POST", "/api/logout", Some(b"{}"), &valid).0, 204);
    assert_eq!(gw.call("GET", "/api/state", None, &valid).0, 401);
}
