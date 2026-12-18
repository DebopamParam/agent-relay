//! The v2 socket (`/v2/ws`, `POST /v2/join`) over real sockets: invites, the handshake and its
//! refusals, minimum versions, liveness, requests and jobs, donor and consumer drops, cancel,
//! and per-request flow control.
//!
//! Each test starts its own `relay-gateway` on a free loopback port with a throwaway data
//! directory. Devices are raw WebSocket clients written here, so every message is visible.

use futures_util::{SinkExt as _, StreamExt as _};
use protocol::frame::{self, MAX_FRAME};
use protocol::handshake::{self, DeviceKey};
use protocol::messages::{AccountStatus, CodexUsageReport, JoinRequest, Role, Usage};
use protocol::{close, Control, RequestId, WINDOW};
use provider::{Meta, Provider};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

const ADMIN: &str = "test-admin-token-0123456789";
const VERSION: &str = "2.0.0";
const SECOND: Duration = Duration::from_secs(1);

// --- The gateway over HTTP ---------------------------------------------------------------

struct Gateway {
    child: Child,
    port: u16,
    cookie: String,
    data: PathBuf,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // The scratch directory goes, unless a test failed (then it is kept to look at).
        if !std::thread::panicking() {
            if let Some(dir) = self.data.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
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
        "relay-gateway-v2-{name}-{}-{}",
        std::process::id(),
        protocol::token_hex(4)
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// Removes a scratch directory when dropped, unless a test failed.
struct Tidy(PathBuf);

impl Drop for Tidy {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

impl Gateway {
    fn start(name: &str, env: &[(&str, &str)]) -> Gateway {
        Self::start_in(scratch(name).join("data"), env)
    }

    fn start_in(data: PathBuf, env: &[(&str, &str)]) -> Gateway {
        let port = free_port();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_relay-gateway"));
        cmd.env("RELAY_ADMIN_TOKEN", ADMIN)
            .env("RELAY_PORT", port.to_string())
            .env("RELAY_DATA", &data)
            // The log lines, kept next to the data folder for tests that check what is logged.
            .stdout(
                data.parent()
                    .and_then(|dir| std::fs::File::create(dir.join("gateway.log")).ok())
                    .map_or_else(Stdio::null, Stdio::from),
            );
        for (k, v) in env {
            cmd.env(k, v);
        }
        let child = cmd.spawn().expect("gateway starts");
        let mut gw = Gateway {
            child,
            port,
            cookie: String::new(),
            data,
        };
        let until = Instant::now() + Duration::from_secs(10);
        while gw.call("GET", "/health", None, &[]).0 != 200 {
            assert!(Instant::now() < until, "gateway did not come up");
            std::thread::sleep(Duration::from_millis(50));
        }
        gw.cookie = gw.login();
        gw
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
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len()
        );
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

    fn json(&self, method: &str, path: &str, payload: Value) -> (u16, Value) {
        let body = payload.to_string();
        let mut headers = vec![("Content-Type", "application/json".to_string())];
        if !self.cookie.is_empty() {
            headers.push(("Cookie", self.cookie.clone()));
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

    fn state(&self) -> Value {
        let (status, _, body) = self.call(
            "GET",
            "/api/state",
            None,
            &[("Cookie", self.cookie.clone())],
        );
        assert_eq!(status, 200);
        serde_json::from_slice(&body).unwrap()
    }

    /// A new invite's token.
    fn invite(&self, body: Value) -> String {
        let (status, made) = self.json("POST", "/api/invites", body);
        assert_eq!(status, 201, "{made}");
        let token = made["token"].as_str().unwrap().to_string();
        assert!(made["link"]
            .as_str()
            .unwrap()
            .ends_with(&format!("/join#{token}")));
        token
    }

    /// Joins with a new key: Ok(device) or Err((status, body)).
    fn join(&self, token: &str, name: &str) -> Result<Device, (u16, Value)> {
        let key = DeviceKey::generate();
        let req = JoinRequest {
            invite: token.into(),
            public_key: key.public_b64(),
            proof: key.sign_join(token),
            name: name.into(),
        };
        let (status, got) = self.json("POST", "/v2/join", serde_json::to_value(&req).unwrap());
        if status != 200 {
            return Err((status, got));
        }
        Ok(Device {
            id: got["device_id"].as_str().unwrap().to_string(),
            key,
            joined: got,
        })
    }

    /// A device that uses the pool.
    fn consumer(&self, name: &str) -> Device {
        let token = self.invite(json!({"name": name, "uses": true}));
        self.join(&token, name).expect("joins")
    }

    /// A device that shares Codex.
    fn donor(&self, name: &str) -> Device {
        let token = self.invite(json!({"name": name, "shares": {"codex": {"5h": 90, "week": 90}}}));
        self.join(&token, name).expect("joins")
    }

    /// Everything the gateway has logged so far.
    fn log(&self) -> String {
        self.data
            .parent()
            .and_then(|dir| std::fs::read_to_string(dir.join("gateway.log")).ok())
            .unwrap_or_default()
    }

    fn donor_state(&self, donor_id: &str) -> Value {
        self.state()["donors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == donor_id)
            .cloned()
            .unwrap_or(Value::Null)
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

struct Device {
    id: String,
    key: DeviceKey,
    joined: Value,
}

impl Device {
    fn donor_id(&self) -> String {
        self.joined["own_donor"].as_str().unwrap().to_string()
    }
}

// --- A device's socket -------------------------------------------------------------------

#[derive(Debug)]
enum Msg {
    Text(Control),
    Bin(RequestId, Vec<u8>),
    Ping,
    Closed(Option<u16>),
}

/// How a connection attempt ended.
#[allow(clippy::large_enum_variant)]
enum Hello {
    Welcome(Box<(Control, Ws)>),
    /// The last control message before the close, and the close code.
    Closed(Option<Control>, Option<u16>),
}

impl Hello {
    fn welcomed(self) -> (Control, Ws) {
        match self {
            Hello::Welcome(w) => *w,
            Hello::Closed(c, code) => panic!("not welcomed: {c:?} close {code:?}"),
        }
    }

    fn refused(self) -> (Option<Control>, Option<u16>) {
        match self {
            Hello::Welcome(_) => panic!("welcomed, expected a refusal"),
            Hello::Closed(c, code) => (c, code),
        }
    }
}

type Socket = WebSocketStream<tokio::net::TcpStream>;

struct Ws {
    sock: Socket,
    /// Logins and slots while sharing: `status` is sent again every 4 s.
    share: Option<(Vec<Provider>, u32)>,
    last_status: Instant,
}

async fn open(port: u16) -> Socket {
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    // Reads up to twice the gateway's cap, so a gateway that sent more would show here.
    let config = WebSocketConfig::default()
        .max_message_size(Some(2 * MAX_FRAME))
        .max_frame_size(Some(2 * MAX_FRAME));
    let (ws, _) = tokio_tungstenite::client_async_with_config(
        format!("ws://127.0.0.1:{port}/v2/ws"),
        tcp,
        Some(config),
    )
    .await
    .expect("websocket handshake");
    ws
}

async fn hello(port: u16, device_id: &str, key: &DeviceKey, version: &str, skew: i64) -> Hello {
    let mut sock = open(port).await;
    let challenge = match tokio::time::timeout(5 * SECOND, sock.next()).await {
        Ok(Some(Ok(Message::Text(t)))) => Control::decode(t.as_str()).unwrap(),
        other => panic!("no challenge: {other:?}"),
    };
    let Control::Challenge { nonce, time, .. } = challenge else {
        panic!("expected a challenge");
    };
    assert!(
        (time - now()).abs() <= 2,
        "the challenge carries the server time"
    );
    let nonce = handshake::parse_nonce(&nonce).unwrap();
    let time = now() + skew;
    let msg = Control::Hello {
        device_id: device_id.into(),
        version: version.into(),
        os: "linux".into(),
        time,
        signature: key.sign_hello(&nonce, device_id, time),
    };
    sock.send(Message::Text(msg.encode().into())).await.unwrap();
    let mut last = None;
    loop {
        match tokio::time::timeout(5 * SECOND, sock.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => match Control::decode(t.as_str()).unwrap() {
                w @ Control::Welcome { .. } => {
                    let ws = Ws {
                        sock,
                        share: None,
                        last_status: Instant::now(),
                    };
                    return Hello::Welcome(Box::new((w, ws)));
                }
                other => last = Some(other),
            },
            Ok(Some(Ok(Message::Close(f)))) => {
                return Hello::Closed(last, f.map(|f| u16::from(f.code)))
            }
            Ok(Some(Ok(_))) => continue,
            Ok(None) | Ok(Some(Err(_))) => return Hello::Closed(last, None),
            Err(_) => panic!("no answer to hello"),
        }
    }
}

async fn connect(gw: &Gateway, d: &Device) -> Ws {
    hello(gw.port, &d.id, &d.key, VERSION, 0).await.welcomed().1
}

/// A connected device that shares Codex, once the gateway has its first status.
async fn sharing(gw: &Gateway, d: &Device, slots: u32) -> Ws {
    let mut ws = connect(gw, d).await;
    ws.set_share(vec![Provider::Codex], slots).await;
    ws.expect("donor_view", 5 * SECOND, |m| {
        matches!(m, Msg::Text(Control::DonorView { .. }))
    })
    .await;
    ws
}

fn codex_headers() -> Vec<(String, String)> {
    [
        ("content-type", "application/json"),
        ("originator", "codex_exec"),
        ("user-agent", "codex_exec/0.164.0 (test)"),
        ("session_id", "s-1"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

fn codex_body(instructions: &str) -> Vec<u8> {
    json!({"model": "gpt-5", "instructions": instructions, "input": [], "stream": true})
        .to_string()
        .into_bytes()
}

const COMPLETED: &[u8] = b"data: {\"type\":\"response.completed\"}\n\n";

fn sse_meta() -> Meta {
    let mut meta = Meta::new();
    meta.insert("content-type".into(), "text/event-stream".into());
    meta
}

/// How a response ended on the consumer's socket.
#[derive(Debug, PartialEq)]
enum End {
    Done,
    Abort(String),
}

impl Ws {
    async fn send(&mut self, c: &Control) {
        self.sock
            .send(Message::Text(c.encode().into()))
            .await
            .expect("send");
    }

    async fn send_data(&mut self, id: RequestId, chunk: &[u8]) {
        let f = frame::encode(id, chunk).unwrap();
        self.sock
            .send(Message::Binary(f.into()))
            .await
            .expect("send");
    }

    async fn status(&mut self) {
        let (logins, slots) = self.share.clone().unwrap_or_default();
        let msg = Control::Status {
            logins,
            slots,
            owner: Value::Null,
            version: VERSION.into(),
            share: self.share.is_some(),
            renew_failed: vec![],
            pool: false,
            accounts: Vec::new(),
        };
        self.send(&msg).await;
        self.last_status = Instant::now();
    }

    async fn set_share(&mut self, logins: Vec<Provider>, slots: u32) {
        self.share = Some((logins, slots));
        self.status().await;
    }

    /// The next message within `wait`; None if none came. A sharing socket keeps sending
    /// its status meanwhile, as the app does.
    async fn next(&mut self, wait: Duration) -> Option<Msg> {
        let until = Instant::now() + wait;
        loop {
            if self.share.is_some() && self.last_status.elapsed() > 4 * SECOND {
                self.status().await;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            match tokio::time::timeout(left.min(SECOND), self.sock.next()).await {
                Err(_) => continue,
                Ok(None) | Ok(Some(Err(_))) => return Some(Msg::Closed(None)),
                Ok(Some(Ok(m))) => {
                    return Some(match m {
                        Message::Text(t) => Msg::Text(Control::decode(t.as_str()).unwrap()),
                        Message::Binary(b) => {
                            assert!(b.len() <= MAX_FRAME, "a frame over the cap");
                            let (id, chunk) = frame::decode(&b).unwrap();
                            Msg::Bin(id, chunk.to_vec())
                        }
                        Message::Ping(_) => Msg::Ping,
                        Message::Close(f) => Msg::Closed(f.map(|f| u16::from(f.code))),
                        _ => continue,
                    })
                }
            }
        }
    }

    /// Skips messages until one matches; panics after `wait`.
    async fn expect(&mut self, what: &str, wait: Duration, pred: impl Fn(&Msg) -> bool) -> Msg {
        let until = Instant::now() + wait;
        let mut seen = Vec::new();
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.next(left).await {
                Some(m) if pred(&m) => return m,
                Some(Msg::Closed(code)) => panic!("closed ({code:?}) waiting for {what}"),
                Some(m) => seen.push(format!("{m:?}")),
                None => panic!("no {what} within {wait:?}; saw {seen:?}"),
            }
        }
    }

    /// A job and its whole body: (wire id, body).
    async fn job(&mut self, wait: Duration) -> (RequestId, Vec<u8>) {
        let Msg::Text(Control::Job {
            id,
            provider,
            body_len,
            ..
        }) = self
            .expect("job", wait, |m| matches!(m, Msg::Text(Control::Job { .. })))
            .await
        else {
            unreachable!()
        };
        assert_eq!(provider, Provider::Codex);
        let mut body = Vec::new();
        while (body.len() as u64) < body_len {
            match self.next(5 * SECOND).await {
                Some(Msg::Bin(fid, chunk)) if fid == id => body.extend_from_slice(&chunk),
                Some(Msg::Bin(..) | Msg::Text(_) | Msg::Ping) => continue,
                other => panic!("job body cut short: {other:?}"),
            }
        }
        (id, body)
    }

    /// The donor's answer, whole.
    async fn answer(&mut self, id: RequestId, data: &[u8]) {
        self.send(&Control::ResHead {
            id,
            status: 200,
            meta: sse_meta(),
        })
        .await;
        self.send_data(id, data).await;
        self.send(&Control::ResEnd {
            id,
            usage: Usage::default(),
            first_byte_ms: Some(1),
        })
        .await;
    }

    /// Sends a request with its body; returns its id.
    async fn req(&mut self, body: &[u8]) -> RequestId {
        self.req_with(body, protocol::new_request_id()).await
    }

    /// The same with a given request id (`rid`, as the app's proxy makes it).
    async fn req_with(&mut self, body: &[u8], rid: String) -> RequestId {
        let id = RequestId::random();
        let msg = Control::Req {
            id,
            provider: Provider::Codex,
            path: "/responses".into(),
            query: String::new(),
            headers: codex_headers(),
            body_len: body.len() as u64,
            rid: Some(rid),
        };
        self.send(&msg).await;
        for f in frame::split(id, body) {
            self.sock.send(Message::Binary(f.into())).await.unwrap();
        }
        id
    }

    /// A request of `provider` to `path` with exactly these headers; returns its id.
    async fn req_raw(
        &mut self,
        provider: Provider,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> RequestId {
        let id = RequestId::random();
        let msg = Control::Req {
            id,
            provider,
            path: path.into(),
            query: String::new(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body_len: body.len() as u64,
            rid: Some(protocol::new_request_id()),
        };
        self.send(&msg).await;
        for f in frame::split(id, body) {
            self.sock.send(Message::Binary(f.into())).await.unwrap();
        }
        id
    }

    /// A response, acking as it reads: (status, body, how it ended).
    async fn response(&mut self, id: RequestId, wait: Duration) -> (u16, Vec<u8>, End) {
        let until = Instant::now() + wait;
        let (mut status, mut body) = (0, Vec::new());
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.next(left).await {
                Some(Msg::Text(Control::ResHead {
                    id: i, status: s, ..
                })) if i == id => status = s,
                Some(Msg::Bin(i, chunk)) if i == id => {
                    body.extend_from_slice(&chunk);
                    let bytes = frame::cost(chunk.len());
                    self.send(&Control::Ack { id, bytes }).await;
                }
                Some(Msg::Text(Control::ResEnd { id: i, .. })) if i == id => {
                    return (status, body, End::Done)
                }
                Some(Msg::Text(Control::ResAbort { id: i, reason })) if i == id => {
                    return (status, body, End::Abort(reason))
                }
                Some(Msg::Closed(code)) => panic!("closed ({code:?}) during a response"),
                Some(_) => continue,
                None => panic!("no end of the response within {wait:?}"),
            }
        }
    }

    async fn close(mut self) {
        let _ = self.sock.close(None).await;
    }
}

// --- Tests -------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invites_are_single_use_and_expire() {
    // An invite lasts about 3 seconds here.
    let gw = Gateway::start("invites", &[("RELAY_SETUP_KEY_DAYS", "0.000035")]);
    let token = gw.invite(json!({"name": "Ann", "uses": true}));
    assert!(token.starts_with("inv_"));
    let d = gw.join(&token, "laptop").expect("joins");
    assert!(d.id.starts_with("app_"));
    assert_eq!(d.joined["person"], "Ann");
    assert_eq!(d.joined["roles"], json!(["uses"]));

    let (status, again) = gw.join(&token, "another").err().expect("used");
    assert_eq!(status, 409);
    assert!(again["error"]["message"]
        .as_str()
        .unwrap()
        .contains("already used"));
    let (status, _) = gw.join("inv_nope", "x").err().expect("unknown");
    assert_eq!(status, 401);

    // A proof over another invite does not carry over.
    let other = gw.invite(json!({"name": "Bob", "uses": true}));
    let key = DeviceKey::generate();
    let forged = JoinRequest {
        invite: other.clone(),
        public_key: key.public_b64(),
        proof: key.sign_join(&token),
        name: "x".into(),
    };
    let (status, _) = gw.json("POST", "/v2/join", serde_json::to_value(&forged).unwrap());
    assert_eq!(status, 400, "a bad proof is refused");

    tokio::time::sleep(4 * SECOND).await;
    let (status, expired) = gw.join(&other, "late").err().expect("expired");
    assert_eq!(status, 401);
    assert!(expired["error"]["message"]
        .as_str()
        .unwrap()
        .contains("expired"));

    // Sharing roles come with the invite.
    let donor = gw.donor("Desk");
    assert_eq!(donor.joined["roles"], json!(["shares"]));
    assert!(donor.donor_id().starts_with("dnr_"));

    // Wrong invites lock the address out, as wrong setup keys do; a good invite then waits too.
    std::thread::scope(|s| {
        for i in 0..10 {
            let gw = &gw;
            s.spawn(move || {
                gw.join(&format!("inv_wrong{i}"), "x")
                    .err()
                    .expect("unknown")
            });
        }
    });
    let fresh = gw.invite(json!({"name": "Cy", "uses": true}));
    let (status, _) = gw.join(&fresh, "x").err().expect("locked out");
    assert_eq!(status, 429);

    let state = gw.state();
    assert_eq!(state["v2"]["devices"].as_array().unwrap().len(), 2);
    let text = state.to_string();
    assert!(
        !text.contains(&token) && !text.contains(&other),
        "no invite tokens in state"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_handshake_refuses_strangers() {
    let gw = Gateway::start("handshake", &[]);
    let d = gw.consumer("Ann");

    let (msg, code) = hello(gw.port, "app_nobody", &DeviceKey::generate(), VERSION, 0)
        .await
        .refused();
    assert_eq!(code, Some(close::REFUSED));
    assert!(matches!(msg, Some(Control::Refused { reason }) if reason == "unknown_device"));

    let (msg, code) = hello(gw.port, &d.id, &DeviceKey::generate(), VERSION, 0)
        .await
        .refused();
    assert_eq!(code, Some(close::REFUSED));
    assert!(matches!(msg, Some(Control::Refused { reason }) if reason == "bad_signature"));

    let (msg, code) = hello(gw.port, &d.id, &d.key, VERSION, -1000)
        .await
        .refused();
    assert_eq!(code, Some(close::REFUSED));
    assert!(matches!(msg, Some(Control::Refused { reason }) if reason == "clock_skew"));

    let (welcome, ws) = hello(gw.port, &d.id, &d.key, VERSION, 0).await.welcomed();
    let Control::Welcome {
        person,
        roles,
        warning,
        ..
    } = welcome
    else {
        unreachable!()
    };
    assert_eq!(
        (person.as_str(), roles, warning),
        ("Ann", vec![Role::Uses], None)
    );
    ws.close().await;

    // A sharing device hears the admin's shares in its welcome, for the app's first run.
    let donor = gw.donor("Bo");
    let (welcome, ws) = hello(gw.port, &donor.id, &donor.key, VERSION, 0)
        .await
        .welcomed();
    let Control::Welcome { shares, .. } = welcome else {
        unreachable!()
    };
    assert_eq!(shares, json!({"codex": {"5h": 90.0, "week": 90.0}}));
    ws.close().await;

    // A removed device is closed with 4401 and cannot come back.
    let mut ws = connect(&gw, &d).await;
    let (status, _) = gw.json("DELETE", &format!("/api/devices/{}", d.id), json!({}));
    assert_eq!(status, 204);
    let m = ws
        .expect("close", 15 * SECOND, |m| matches!(m, Msg::Closed(_)))
        .await;
    assert!(matches!(m, Msg::Closed(Some(close::REVOKED))), "{m:?}");
    let (_, code) = hello(gw.port, &d.id, &d.key, VERSION, 0).await.refused();
    assert_eq!(code, Some(close::REFUSED));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_app_is_warned_then_closed_with_4426() {
    let gw = Gateway::start("version", &[]);
    let d = gw.consumer("Ann");

    let (status, _) = gw.json(
        "POST",
        "/api/min-version",
        json!({"version": "9.0.0", "enforce": "24h"}),
    );
    assert_eq!(status, 200);
    let (welcome, mut old) = hello(gw.port, &d.id, &d.key, VERSION, 0).await.welcomed();
    let Control::Welcome { warning, .. } = welcome else {
        unreachable!()
    };
    let warning = warning.expect("a warning before the deadline");
    assert!(warning.contains("9.0.0"), "{warning}");
    assert!(
        warning.contains("UTC") && !warning.contains("Unix time"),
        "human-readable UTC deadline: {warning}"
    );
    // Clearing min-version immediately pushes a fresh Welcome clearing the warning, and setting
    // it again immediately pushes a fresh Welcome to the already-connected socket.
    let (status, _) = gw.json("POST", "/api/min-version", json!({"version": null}));
    assert_eq!(status, 200);
    old.expect("warning cleared live", 5 * SECOND, |m| {
        matches!(m, Msg::Text(Control::Welcome { warning: None, .. }))
    })
    .await;
    let (status, _) = gw.json(
        "POST",
        "/api/min-version",
        json!({"version": "9.0.0", "enforce": "24h"}),
    );
    assert_eq!(status, 200);
    old.expect("warning pushed live", 5 * SECOND, |m| {
        matches!(m, Msg::Text(Control::Welcome { warning: Some(w), .. }) if w.contains("9.0.0") && w.contains("UTC"))
    })
    .await;
    // The challenge itself names the minimum and its deadline.
    let mut sock = open(gw.port).await;
    let Some(Ok(Message::Text(t))) = sock.next().await else {
        panic!("no challenge")
    };
    let Control::Challenge {
        min_version,
        deadline,
        ..
    } = Control::decode(t.as_str()).unwrap()
    else {
        panic!("expected a challenge")
    };
    assert_eq!(min_version.as_deref(), Some("9.0.0"));
    assert!(deadline.unwrap() > now() + 23 * 3600);
    drop(sock);

    let (status, _) = gw.json(
        "POST",
        "/api/min-version",
        json!({"version": "9.0.0", "enforce": "now"}),
    );
    assert_eq!(status, 200);
    let (msg, code) = hello(gw.port, &d.id, &d.key, VERSION, 0).await.refused();
    assert_eq!(code, Some(close::UPGRADE));
    assert!(
        matches!(msg, Some(Control::UpgradeRequired { min_version }) if min_version == "9.0.0")
    );

    // The socket that was let in with a warning is told and closed too.
    old.expect("upgrade_required", 15 * SECOND, |m| {
        matches!(m, Msg::Text(Control::UpgradeRequired { .. }))
    })
    .await;
    let m = old
        .expect("close", 5 * SECOND, |m| matches!(m, Msg::Closed(_)))
        .await;
    assert!(matches!(m, Msg::Closed(Some(close::UPGRADE))), "{m:?}");

    // A new enough app comes in without a warning.
    let (welcome, _ws) = hello(gw.port, &d.id, &d.key, "9.0.1", 0).await.welcomed();
    assert!(matches!(welcome, Control::Welcome { warning: None, .. }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sockets_are_pinged_capped_and_donors_go_offline() {
    let gw = Gateway::start("liveness", &[]);
    let c = gw.consumer("Ann");
    let d = gw.donor("Desk");

    // One status, then silence: offline 15 s after it, while the socket stays open.
    let mut donor = connect(&gw, &d).await;
    donor.set_share(vec![Provider::Codex], 2).await;
    let Msg::Text(Control::DonorView { view, .. }) = donor
        .expect("donor_view", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::DonorView { .. }))
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(view["id"], d.donor_id().as_str());
    assert_eq!(view["logins"], json!(["codex"]));
    donor.share = None; // stop the status loop without saying so
    assert_eq!(gw.donor_state(&d.donor_id())["state"], "ready");

    // The gateway pings within 10 s: a socket behind Cloudflare is never quiet for long.
    let mut ws = connect(&gw, &c).await;
    let started = Instant::now();
    ws.expect("ping", 12 * SECOND, |m| matches!(m, Msg::Ping))
        .await;
    assert!(started.elapsed() < 11 * SECOND);
    // Pongs go back on their own; the donor socket answers its pings while reading.
    let until = Instant::now() + 7 * SECOND;
    while Instant::now() < until {
        let _ = donor.next(SECOND).await;
    }
    assert_eq!(gw.donor_state(&d.donor_id())["state"], "offline");

    // A sharing-only device does not use the pool.
    let id = donor.req(&codex_body("x")).await;
    let (status, body, end) = donor.response(id, 5 * SECOND).await;
    assert_eq!((status, end), (403, End::Done));
    assert!(String::from_utf8_lossy(&body).contains("does not use the pool"));

    // A frame over 256 KiB closes the socket. The gateway may reset it while the frame is
    // still being written, which is the same outcome.
    if ws
        .sock
        .send(Message::Binary(vec![0u8; MAX_FRAME + 1].into()))
        .await
        .is_ok()
    {
        ws.expect("close", 5 * SECOND, |m| matches!(m, Msg::Closed(_)))
            .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_donor_drop_before_the_first_byte_moves_the_request_and_the_donor_reconnects() {
    let gw = Gateway::start("requeue", &[]);
    let c = gw.consumer("Ann");
    let a = gw.donor("A");
    let b = gw.donor("B");

    let mut da = sharing(&gw, &a, 2).await;
    let mut cc = connect(&gw, &c).await;
    let id = cc.req(&codex_body("one")).await;
    let (_, body) = da.job(10 * SECOND).await;
    // The gateway rebuilt the body; nothing of the consumer's framing comes through.
    let job: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        (job["model"].as_str(), job["instructions"].as_str()),
        (Some("gpt-5"), Some("one"))
    );

    let mut db = sharing(&gw, &b, 2).await;
    da.close().await; // before any byte of the answer
    let (wid, _) = db.job(15 * SECOND).await;
    db.answer(
        wid,
        b"data: {\"type\":\"response.completed\",\"id\":\"from-b\"}\n\n",
    )
    .await;
    let (status, body, end) = cc.response(id, 10 * SECOND).await;
    assert_eq!(
        (status, body.as_slice(), end),
        (
            200,
            &b"data: {\"type\":\"response.completed\",\"id\":\"from-b\"}\n\n"[..],
            End::Done
        )
    );

    // A reconnects; B stops offering Codex, so the next request can only go to A.
    let mut da = sharing(&gw, &a, 2).await;
    db.set_share(vec![], 2).await;
    db.expect("donor_view", 5 * SECOND, |m| {
        matches!(m, Msg::Text(Control::DonorView { .. }))
    })
    .await;
    let id = cc.req(&codex_body("two")).await;
    let (wid, _) = da.job(15 * SECOND).await;
    da.answer(
        wid,
        b"data: {\"type\":\"response.completed\",\"id\":\"from-a\"}\n\n",
    )
    .await;
    let (status, body, end) = cc.response(id, 10 * SECOND).await;
    assert_eq!(
        (status, body.as_slice(), end),
        (
            200,
            &b"data: {\"type\":\"response.completed\",\"id\":\"from-a\"}\n\n"[..],
            End::Done
        )
    );
    let state = gw.state();
    assert_eq!(state["totals"]["failed"], 0, "{}", state["totals"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_donor_drop_after_the_first_byte_aborts_the_response() {
    let gw = Gateway::start("abort", &[]);
    let c = gw.consumer("Ann");
    let a = gw.donor("A");
    let mut da = sharing(&gw, &a, 2).await;
    let mut cc = connect(&gw, &c).await;

    let id = cc.req(&codex_body("one")).await;
    let (wid, _) = da.job(10 * SECOND).await;
    da.send(&Control::ResHead {
        id: wid,
        status: 200,
        meta: sse_meta(),
    })
    .await;
    da.send_data(wid, b"data: partial\n\n").await;
    // The consumer has the first byte before the donor goes.
    cc.expect(
        "res_head",
        10 * SECOND,
        |m| matches!(m, Msg::Text(Control::ResHead { id: i, .. }) if *i == id),
    )
    .await;
    da.close().await;
    let (_, body, end) = cc.response(id, 10 * SECOND).await;
    assert!(matches!(end, End::Abort(_)), "{end:?}");
    assert_eq!(body, b"data: partial\n\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_and_a_consumer_drop_reach_the_donor() {
    let gw = Gateway::start("cancel", &[]);
    let c = gw.consumer("Ann");
    let a = gw.donor("A");
    let mut da = sharing(&gw, &a, 4).await;
    let mut cc = connect(&gw, &c).await;

    // cancel: consumer → gateway → donor
    let id = cc.req(&codex_body("one")).await;
    let (wid, _) = da.job(10 * SECOND).await;
    da.send(&Control::ResHead {
        id: wid,
        status: 200,
        meta: sse_meta(),
    })
    .await;
    da.send_data(wid, b"data: a\n\n").await;
    cc.expect(
        "res_head",
        10 * SECOND,
        |m| matches!(m, Msg::Text(Control::ResHead { id: i, .. }) if *i == id),
    )
    .await;
    cc.send(&Control::Cancel {
        id,
        reason: "client_gone".into(),
    })
    .await;
    da.expect(
        "cancel",
        5 * SECOND,
        |m| matches!(m, Msg::Text(Control::Cancel { id: i, .. }) if *i == wid),
    )
    .await;

    // A consumer whose socket drops mid-request: its job is cancelled on the donor.
    let id = cc.req(&codex_body("two")).await;
    let (wid, _) = da.job(10 * SECOND).await;
    da.send(&Control::ResHead {
        id: wid,
        status: 200,
        meta: sse_meta(),
    })
    .await;
    cc.expect(
        "res_head",
        10 * SECOND,
        |m| matches!(m, Msg::Text(Control::ResHead { id: i, .. }) if *i == id),
    )
    .await;
    cc.close().await;
    da.expect(
        "cancel",
        5 * SECOND,
        |m| matches!(m, Msg::Text(Control::Cancel { id: i, .. }) if *i == wid),
    )
    .await;

    // And before the first byte too.
    let mut cc = connect(&gw, &c).await;
    let _ = cc.req(&codex_body("three")).await;
    let (wid, _) = da.job(10 * SECOND).await;
    cc.close().await;
    da.expect(
        "cancel",
        5 * SECOND,
        |m| matches!(m, Msg::Text(Control::Cancel { id: i, .. }) if *i == wid),
    )
    .await;

    // The consumer reconnects and carries on.
    let mut cc = connect(&gw, &c).await;
    let id = cc.req(&codex_body("four")).await;
    let (wid, _) = da.job(10 * SECOND).await;
    da.answer(wid, COMPLETED).await;
    let (status, _, end) = cc.response(id, 10 * SECOND).await;
    assert_eq!((status, end), (200, End::Done));
}

/// The request event in `recent` with this id, once the request has ended.
fn ended_event(gw: &Gateway, rid: &str) -> Value {
    let until = Instant::now() + 10 * SECOND;
    loop {
        let state = gw.state();
        if let Some(e) = state["recent"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == rid)
        {
            return e.clone();
        }
        assert!(
            Instant::now() < until,
            "no end of {rid}: {}",
            state["recent"]
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn premature_eof_and_provider_errors_abort_without_replay() {
    let gw = Gateway::start("truncated", &[]);
    let donor = gw.donor("A");
    let mut da = sharing(&gw, &donor, 4).await;
    let mut cc = connect(&gw, &gw.consumer("Ann")).await;
    let delta = b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"once\"}\n\n";
    for (tail, reason) in [
        ("", "Stream truncated"),
        ("data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"private-provider-detail\"}}}\n\n", "Provider stream error"),
    ] {
        let rid = protocol::new_request_id();
        let id = cc.req_with(&codex_body("stream"), rid.clone()).await;
        let (wid, _) = da.job(5 * SECOND).await;
        let data = [delta.as_slice(), tail.as_bytes()].concat();
        da.answer(wid, &data).await;
        let (status, body, end) = cc.response(id, 5 * SECOND).await;
        assert_eq!((status, body), (200, data));
        assert!(matches!(end, End::Abort(_)), "{end:?}");
        let e = ended_event(&gw, &rid);
        assert_eq!(e["phase"], "failed");
        assert_eq!(e["reason"], reason);
        assert!(!e.to_string().contains("private-provider-detail"));
    }
    assert_eq!(gw.state()["totals"]["failed"], 2);
    assert_eq!(
        gw.donor_state(&donor.donor_id())["providers"]["codex"]["state"],
        "ok"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_request_event_says_which_side_ended_a_stream() {
    let gw = Gateway::start("ended", &[]);
    let c = gw.consumer("Ann");
    let a = gw.donor("A");
    let mut da = sharing(&gw, &a, 4).await;
    let mut cc = connect(&gw, &c).await;
    let completed = b"event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":120,\"output_tokens\":9}}}\n\n";

    // A head and some data from the donor, seen by the consumer.
    async fn begin(cc: &mut Ws, da: &mut Ws, rid: &str, data: &[u8]) -> (RequestId, RequestId) {
        let id = cc.req_with(&codex_body(rid), rid.into()).await;
        let (wid, _) = da.job(10 * SECOND).await;
        da.send(&Control::ResHead {
            id: wid,
            status: 200,
            meta: sse_meta(),
        })
        .await;
        da.send_data(wid, data).await;
        let want = data.len();
        let mut got = 0;
        while got < want {
            if let Msg::Bin(_, chunk) = cc
                .expect(
                    "data",
                    10 * SECOND,
                    |m| matches!(m, Msg::Bin(i, _) if *i == id),
                )
                .await
            {
                got += chunk.len();
            }
        }
        (id, wid)
    }

    // Codex hangs up once `response.completed` arrives, before the donor's end: done, with
    // its tokens.
    let rid = protocol::new_request_id();
    let (id, wid) = begin(&mut cc, &mut da, &rid, completed).await;
    cc.send(&Control::Cancel {
        id,
        reason: "client_gone".into(),
    })
    .await;
    da.expect(
        "cancel",
        5 * SECOND,
        |m| matches!(m, Msg::Text(Control::Cancel { id: i, .. }) if *i == wid),
    )
    .await;
    let e = ended_event(&gw, &rid);
    assert_eq!(
        (&e["phase"], &e["ended"], &e["input_tokens"]),
        (&json!("done"), &json!("client"), &json!(120)),
        "{e}"
    );

    // The client stops an answer midway: cancelled, not failed.
    let rid = protocol::new_request_id();
    let (id, _) = begin(&mut cc, &mut da, &rid, b"data: {\"type\":\"x\"}\n\n").await;
    cc.send(&Control::Cancel {
        id,
        reason: "client_gone".into(),
    })
    .await;
    let e = ended_event(&gw, &rid);
    assert_eq!(
        (&e["phase"], &e["ended"], &e["reason"]),
        (
            &json!("cancelled"),
            &json!("client"),
            &json!("Cancelled by the client")
        ),
        "{e}"
    );
    assert!(e["first_byte_ms"].as_i64().is_some(), "{e}");

    // The donor ends the answer broken: a failure, the donor's.
    let rid = protocol::new_request_id();
    let (id, wid) = begin(&mut cc, &mut da, &rid, b"data: {\"type\":\"x\"}\n\n").await;
    da.send(&Control::ResAbort {
        id: wid,
        reason: "provider stream broke".into(),
    })
    .await;
    let (_, _, end) = cc.response(id, 10 * SECOND).await;
    assert!(matches!(end, End::Abort(_)), "{end:?}");
    let e = ended_event(&gw, &rid);
    assert_eq!(
        (&e["phase"], &e["ended"], &e["reason"]),
        (
            &json!("failed"),
            &json!("donor"),
            &json!("Stream interrupted")
        ),
        "{e}"
    );

    // A newer donor that saw the provider's stream end without its terminal event.
    let rid = protocol::new_request_id();
    let (id, wid) = begin(&mut cc, &mut da, &rid, b"data: {\"type\":\"x\"}\n\n").await;
    da.send(&Control::ResAbort {
        id: wid,
        reason: "stream_truncated".into(),
    })
    .await;
    let (_, _, end) = cc.response(id, 10 * SECOND).await;
    assert!(matches!(end, End::Abort(_)), "{end:?}");
    let e = ended_event(&gw, &rid);
    assert_eq!(
        (&e["phase"], &e["ended"], &e["reason"]),
        (
            &json!("failed"),
            &json!("donor"),
            &json!("Stream truncated")
        ),
        "{e}"
    );

    // An end after the last event from the donor's side is still the donor's failure.
    let rid = protocol::new_request_id();
    let (id, wid) = begin(&mut cc, &mut da, &rid, completed).await;
    da.send(&Control::ResAbort {
        id: wid,
        reason: "provider stream broke".into(),
    })
    .await;
    let _ = cc.response(id, 10 * SECOND).await;
    let e = ended_event(&gw, &rid);
    assert_eq!(
        (&e["phase"], &e["ended"]),
        (&json!("failed"), &json!("donor")),
        "{e}"
    );

    // The donor's socket closes mid-answer: a failure, the donor lost.
    let rid = protocol::new_request_id();
    let (id, _) = begin(&mut cc, &mut da, &rid, b"data: {\"type\":\"x\"}\n\n").await;
    da.close().await;
    let (_, _, end) = cc.response(id, 10 * SECOND).await;
    assert!(matches!(end, End::Abort(_)), "{end:?}");
    let e = ended_event(&gw, &rid);
    assert_eq!(
        (&e["phase"], &e["ended"]),
        (&json!("failed"), &json!("donor_lost")),
        "{e}"
    );

    // Only the donor's failures count as failed.
    let totals = gw.state()["totals"].clone();
    assert_eq!(
        (&totals["requests"], &totals["failed"]),
        (&json!(1), &json!(4)),
        "{totals}"
    );
}

/// What the donor task saw of the slow request.
struct DonorReport {
    /// Bytes of the slow answer sent when its window ran out with no ack for a second.
    sent_at_stall: Option<usize>,
}

const SLOW_TOTAL: usize = 3 * 1024 * 1024;
const PIECE: usize = 64 * 1024;

/// Answers two jobs: "slow" streams [`SLOW_TOTAL`] bytes within its window, "fast" a little
/// and ends at once.
async fn backpressure_donor(
    mut da: Ws,
    mut done: tokio::sync::oneshot::Receiver<()>,
) -> DonorReport {
    let mut ids: HashMap<String, RequestId> = HashMap::new();
    while ids.len() < 2 {
        let (wid, body) = da.job(10 * SECOND).await;
        let job: Value = serde_json::from_slice(&body).unwrap();
        ids.insert(job["instructions"].as_str().unwrap().to_string(), wid);
    }
    let (slow, fast) = (ids["slow"], ids["fast"]);
    for id in [slow, fast] {
        da.send(&Control::ResHead {
            id,
            status: 200,
            meta: sse_meta(),
        })
        .await;
    }
    let piece = vec![b'x'; PIECE];
    let mut last = piece.clone();
    let tail = [b"\n\n".as_slice(), COMPLETED].concat();
    last[PIECE - tail.len()..].copy_from_slice(&tail);
    let cost = frame::cost(PIECE);
    let (mut credit, mut sent) = (WINDOW, 0usize);
    while credit >= cost {
        da.send_data(slow, &piece).await;
        credit -= cost;
        sent += PIECE;
    }
    for _ in 0..3 {
        da.send_data(fast, &piece).await;
    }
    da.send_data(fast, &last).await;
    da.send(&Control::ResEnd {
        id: fast,
        usage: Usage::default(),
        first_byte_ms: Some(1),
    })
    .await;
    let mut report = DonorReport {
        sent_at_stall: None,
    };
    let mut quiet_since = Instant::now();
    let until = Instant::now() + Duration::from_secs(60);
    while sent < SLOW_TOTAL {
        assert!(Instant::now() < until, "the slow answer never finished");
        while credit >= cost && sent < SLOW_TOTAL {
            da.send_data(
                slow,
                if sent + PIECE == SLOW_TOTAL {
                    &last
                } else {
                    &piece
                },
            )
            .await;
            credit -= cost;
            sent += PIECE;
            quiet_since = Instant::now();
        }
        match da.next(Duration::from_millis(200)).await {
            Some(Msg::Text(Control::Ack { id, bytes })) if id == slow => {
                assert!(bytes <= WINDOW);
                credit = (credit + bytes).min(WINDOW);
            }
            Some(Msg::Closed(code)) => panic!("donor closed: {code:?}"),
            _ => {
                if report.sent_at_stall.is_none() && quiet_since.elapsed() > SECOND {
                    report.sent_at_stall = Some(sent);
                }
            }
        }
    }
    da.send(&Control::ResEnd {
        id: slow,
        usage: Usage::default(),
        first_byte_ms: Some(1),
    })
    .await;
    // Keep the socket (and its status) up until the consumer is done. Late acks may still
    // arrive: closing on the first one could cut the answer before the gateway passes its end.
    let until = Instant::now() + 10 * SECOND;
    while Instant::now() < until {
        tokio::select! {
            _ = &mut done => break,
            m = da.next(Duration::from_millis(200)) => {
                if matches!(m, Some(Msg::Closed(_))) {
                    break;
                }
            }
        }
    }
    report
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_request_pauses_alone_while_others_on_the_socket_flow() {
    let gw = Gateway::start("backpressure", &[]);
    let c = gw.consumer("Ann");
    let a = gw.donor("A");
    let da = sharing(&gw, &a, 4).await;
    let mut cc = connect(&gw, &c).await;

    let slow = cc.req(&codex_body("slow")).await;
    let fast = cc.req(&codex_body("fast")).await;
    let (consumer_done, done) = tokio::sync::oneshot::channel();
    let donor = tokio::spawn(backpressure_donor(da, done));

    // Read everything, ack only the fast request, until it ends and the slow one has been
    // quiet for a second: its window is full and it waits, the socket does not.
    let (mut slow_bytes, mut slow_cost, mut fast_bytes) = (0usize, 0u64, 0usize);
    let (mut fast_done, mut slow_quiet) = (false, Instant::now());
    while !(fast_done && slow_quiet.elapsed() > SECOND) {
        match cc.next(Duration::from_millis(200)).await {
            Some(Msg::Bin(id, chunk)) if id == slow => {
                slow_bytes += chunk.len();
                slow_cost += frame::cost(chunk.len());
                slow_quiet = Instant::now();
            }
            Some(Msg::Bin(id, chunk)) if id == fast => {
                fast_bytes += chunk.len();
                let bytes = frame::cost(chunk.len());
                cc.send(&Control::Ack { id, bytes }).await;
            }
            Some(Msg::Text(Control::ResEnd { id, .. })) if id == fast => fast_done = true,
            Some(Msg::Text(Control::ResEnd { id, .. } | Control::ResAbort { id, .. }))
                if id == slow =>
            {
                panic!("the slow request ended while paused")
            }
            Some(Msg::Closed(code)) => panic!("consumer closed: {code:?}"),
            _ => {}
        }
    }
    assert_eq!(
        fast_bytes,
        4 * PIECE,
        "the fast request finished while the slow one waited"
    );
    assert!(
        slow_bytes > 0 && slow_cost <= WINDOW,
        "{slow_bytes} bytes, cost {slow_cost}, past the window"
    );

    // Ack the slow request: it resumes and completes.
    cc.send(&Control::Ack {
        id: slow,
        bytes: slow_cost,
    })
    .await;
    let (_, rest, end) = cc.response(slow, Duration::from_secs(60)).await;
    assert_eq!(end, End::Done);
    assert_eq!(slow_bytes + rest.len(), SLOW_TOTAL);

    let _ = consumer_done.send(());
    let report = donor.await.unwrap();
    let stalled = report.sent_at_stall.expect("the donor waited for window");
    // At most the consumer's window plus the donor's own were in flight before the ack.
    assert!(stalled as u64 <= 2 * WINDOW, "{stalled}");
}

// --- People, the invite page and updates (M5) --------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admin_share_caps_range_from_one_to_ninety() {
    let gw = Gateway::start("share-caps", &[]);
    let desk = gw.donor("Desk");
    let path = format!("/api/devices/{}/shares", desk.id);
    for (cap, invite_status, edit_status) in [(0.9, 400, 400), (91.0, 400, 400), (90.0, 201, 200)] {
        let shares = json!({"codex": {"5h": cap, "week": 1}});
        let (status, out) = gw.json(
            "POST",
            "/api/invites",
            json!({"name": "Laptop", "shares": shares}),
        );
        assert_eq!(status, invite_status, "{out}");
        let (status, out) = gw.json("POST", &path, json!({"shares": shares}));
        assert_eq!(status, edit_status, "{out}");
    }
    let codex = &gw.donor_state(&desk.donor_id())["providers"]["codex"]["donation"];
    assert_eq!(codex["5h"]["admin_share"], json!(90.0));
    assert_eq!(codex["5h"]["owner_share"], Value::Null);
    assert_eq!(codex["5h"]["share"], json!(70.0));
    assert_eq!(codex["week"]["share"], json!(1.0));

    let mut ws = sharing(&gw, &desk, 2).await;
    for (requested, effective) in [(80.0, 80.0), (100.0, 90.0)] {
        ws.send(&Control::Status {
            logins: vec![Provider::Codex],
            slots: 2,
            owner: json!({"shares": {"codex": {"5h": requested}}}),
            version: VERSION.into(),
            share: true,
            renew_failed: vec![],
            pool: false,
            accounts: Vec::new(),
        })
        .await;
        let msg = ws
            .expect("donor_view", 5 * SECOND, |m| {
                matches!(m, Msg::Text(Control::DonorView { .. }))
            })
            .await;
        let Msg::Text(Control::DonorView { view, .. }) = msg else {
            unreachable!()
        };
        let five = &view["providers"]["codex"]["donation"]["5h"];
        assert_eq!(five["owner_share"], json!(requested));
        assert_eq!(five["share"], json!(effective));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_saved_admin_shares_are_capped() {
    let data = scratch("old-shares").join("data");
    std::fs::create_dir_all(&data).unwrap();
    let desk = Device {
        id: "desk".into(),
        key: DeviceKey::generate(),
        joined: json!({"own_donor": "desk-donor"}),
    };
    let donor_id = desk.donor_id();
    let state = json!({
        "donors": [{
            "id": donor_id, "name": "Desk", "token_sha": "v2:desk",
            "shares": {"codex": {"5h": 100, "week": 80}}
        }],
        "devices": [{
            "id": desk.id, "name": "Desk", "person": "Ada", "donor_id": donor_id,
            "public_key": desk.key.public_b64()
        }]
    });
    std::fs::write(data.join("state.json"), state.to_string()).unwrap();
    let gw = Gateway::start_in(data, &[]);
    let mut ws = connect(&gw, &desk).await;
    for (owner, expected) in [
        (Value::Null, (70.0, 70.0)),
        (
            json!({"shares": {"codex": {"5h": 100, "week": 100}}}),
            (90.0, 80.0),
        ),
    ] {
        ws.send(&Control::Status {
            logins: vec![Provider::Codex],
            slots: 2,
            owner,
            version: VERSION.into(),
            share: true,
            renew_failed: Vec::new(),
            pool: false,
            accounts: Vec::new(),
        })
        .await;
        let Msg::Text(Control::DonorView { view, .. }) = ws
            .expect("donor view", 5 * SECOND, |m| {
                matches!(m, Msg::Text(Control::DonorView { .. }))
            })
            .await
        else {
            unreachable!()
        };
        let codex = &view["providers"]["codex"]["donation"];
        assert_eq!(
            (
                codex["5h"]["share"].as_f64(),
                codex["week"]["share"].as_f64()
            ),
            (Some(expected.0), Some(expected.1))
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_invite_page_and_the_admins_people_calls() {
    let gw = Gateway::start("people", &[]);
    for path in ["/join", "/join/x", "/get/app"] {
        let (status, head, body) = gw.call("GET", path, None, &[]);
        assert_eq!(status, 200, "{path} is public");
        assert!(head.to_ascii_lowercase().contains("text/html"));
        assert!(String::from_utf8_lossy(&body).contains("Open in Agent Relay"));
    }
    let anon = |path: &str, body: Value| {
        let (status, _, raw) = gw.call(
            "POST",
            path,
            Some(body.to_string().as_bytes()),
            &[("Content-Type", "application/json".into())],
        );
        (
            status,
            serde_json::from_slice::<Value>(&raw).unwrap_or(Value::Null),
        )
    };

    // The page learns who an invite is for, and nothing secret.
    let token = gw.invite(json!({"person": "Riya", "name": "Desk PC",
                                 "shares": {"claude": {"5h": 30, "week": 15}}}));
    let (status, info) = anon("/v2/invite", json!({"invite": token}));
    assert_eq!(status, 200, "{info}");
    assert_eq!(info["state"], "ok");
    assert_eq!(info["person"], "Riya");
    assert_eq!(info["name"], "Desk PC");
    assert_eq!(info["shares"]["claude"]["5h"], json!(30.0));
    assert_eq!(info["uses"], false);
    assert!(!info.to_string().contains(&token));
    let invites = gw.state()["v2"]["invites"].clone();
    assert!(
        invites[0]["opened_at"].as_f64().is_some(),
        "the dashboard sees it was opened"
    );
    let (status, _) = anon("/v2/invite", json!({"invite": "inv_unknown"}));
    assert_eq!(status, 404);
    let (status, _) = anon("/v2/invite", json!({"invite": "dnr_x"}));
    assert_eq!(status, 400);

    // Revoking an unused invite stops it at once; a used one is refused.
    let id = invites[0]["id"].as_str().unwrap().to_string();
    let (status, _) = gw.json("DELETE", &format!("/api/invites/{id}"), json!({}));
    assert_eq!(status, 204);
    let (status, _) = anon("/v2/invite", json!({"invite": token}));
    assert_eq!(status, 404);
    assert!(gw.join(&token, "late").is_err());
    let desk = gw.donor("Desk");
    let used = gw.state()["v2"]["invite_history"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, _) = gw.json("DELETE", &format!("/api/invites/{used}"), json!({}));
    assert_eq!(status, 409);

    // Changing a computer's shares takes effect in the pool and reaches the app in a welcome.
    let mut ws = sharing(&gw, &desk, 2).await;
    let (status, out) = gw.json(
        "POST",
        &format!("/api/devices/{}/shares", desk.id),
        json!({"shares": {"codex": {"5h": 25, "week": 12}}}),
    );
    assert_eq!(status, 200, "{out}");
    let codex = &gw.donor_state(&desk.donor_id())["providers"]["codex"]["donation"];
    assert_eq!(codex["5h"]["admin_share"], json!(25.0));
    assert_eq!(codex["week"]["admin_share"], json!(12.0));
    let msg = ws
        .expect("a new welcome", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::Welcome { .. }))
        })
        .await;
    let Msg::Text(Control::Welcome { shares, .. }) = msg else {
        unreachable!()
    };
    assert_eq!(shares["codex"]["5h"], json!(25.0));
    for bad in [
        json!({}),
        json!({"shares": {"codex": {"5h": 0}}}),
        json!({"shares": {"codex": {"5h": 91, "week": 12}}}),
    ] {
        let (status, _) = gw.json("POST", &format!("/api/devices/{}/shares", desk.id), bad);
        assert_eq!(status, 400);
    }
    let user = gw.consumer("Laptop");
    let (status, _) = gw.json(
        "POST",
        &format!("/api/devices/{}/shares", user.id),
        json!({"shares": {"codex": {"5h": 25}}}),
    );
    assert_eq!(status, 400, "a computer that only uses has no shares");

    // The model allowlist: checked per agent, kept in the state file, shown in the policy.
    let (status, _) = gw.json(
        "POST",
        "/api/models",
        json!({"provider": "claude", "models": ["gpt-5"]}),
    );
    assert_eq!(status, 400, "not a Claude model");
    let (status, _) = gw.json(
        "POST",
        "/api/models",
        json!({"provider": "codex", "models": ["claude-x"]}),
    );
    assert_eq!(status, 400, "not a Codex model");
    let (status, _) = gw.json(
        "POST",
        "/api/models",
        json!({"provider": "codex", "models": ["gpt-?"]}),
    );
    assert_eq!(status, 400, "only a trailing *");
    let (status, out) = gw.json(
        "POST",
        "/api/models",
        json!({"provider": "codex", "models": ["gpt-6*", "gpt-5"]}),
    );
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["policy"]["models"]["codex"], json!(["gpt-6*", "gpt-5"]));
    assert_eq!(
        gw.state()["gateway"]["policy"]["models"]["codex"],
        json!(["gpt-6*", "gpt-5"])
    );
    let (status, out) = gw.json(
        "POST",
        "/api/models",
        json!({"provider": "codex", "models": []}),
    );
    assert_eq!(status, 200);
    assert!(
        out["policy"]["models"].get("codex").is_none(),
        "empty allows the family again"
    );

    // Without the admin cookie, none of it.
    let (status, _, _) = gw.call(
        "POST",
        "/api/models",
        Some(br#"{"provider":"codex","models":[]}"#),
        &[("Content-Type", "application/json".into())],
    );
    assert_eq!(status, 401);
    ws.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn updates_and_downloads_come_from_the_releases_folder() {
    let releases = scratch("releases-dir");
    let _tidy = Tidy(releases.clone());
    let gw = Gateway::start(
        "releases",
        &[
            ("RELAY_RELEASES", releases.to_str().unwrap()),
            ("RELAY_PUBLIC_URL", "https://relay.example"),
        ],
    );
    let (status, _, _) = gw.call("GET", "/get/app/latest.json", None, &[]);
    assert_eq!(status, 404, "no release yet");
    let (status, _, _) = gw.call("GET", "/v2/update/linux/aarch64/0.1.0", None, &[]);
    assert_eq!(status, 204, "no release: no update");

    std::fs::write(
        releases.join("agent-relay_0.2.0_aarch64.AppImage"),
        b"appimage bytes",
    )
    .unwrap();
    std::fs::write(releases.join("agent-relay_0.2.0_arm64.deb"), b"deb bytes").unwrap();
    std::fs::write(
        releases.join("agent-relay_0.2.0_x64-setup.exe"),
        b"MZ setup",
    )
    .unwrap();
    std::fs::write(releases.join("secret.key"), b"never served").unwrap();
    std::fs::write(
        releases.join("latest.json"),
        json!({
            "version": "0.2.0", "notes": "Better", "pub_date": "2026-11-23T10:00:00Z",
            "platforms": {
                "linux-aarch64-appimage": {"url": "agent-relay_0.2.0_aarch64.AppImage", "signature": "c2ln"},
                "linux-aarch64-deb": {"url": "agent-relay_0.2.0_arm64.deb", "signature": "ZGVi"},
                "linux-aarch64": {"url": "agent-relay_0.2.0_aarch64.AppImage", "signature": "c2ln"},
                "linux-x86_64": {"url": "missing.AppImage", "signature": "eA=="},
                "linux-aarch64-rpm": {"url": "agent-relay_0.2.0_arm64.deb", "signature": ""},
                "windows-x86_64-nsis": {"url": "agent-relay_0.2.0_x64-setup.exe", "signature": "bnNpcw=="},
                "windows-x86_64": {"url": "agent-relay_0.2.0_x64-setup.exe", "signature": "bnNpcw=="}
            },
            "downloads": [
                {"os": "linux", "arch": "aarch64", "kind": "deb", "file": "agent-relay_0.2.0_arm64.deb", "size": 9, "sha256": "x"},
                {"os": "windows", "arch": "x86_64", "kind": "nsis", "file": "agent-relay_0.2.0_x64-setup.exe", "size": 8, "sha256": "x"},
                {"os": "linux", "arch": "aarch64", "kind": "appimage", "file": "../secret.key", "size": 1, "sha256": "x"}
            ]
        })
        .to_string(),
    )
    .unwrap();

    let get = |path: &str| {
        let (status, _, body) = gw.call("GET", path, None, &[]);
        (
            status,
            serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null),
        )
    };
    let (status, up) = get("/v2/update/linux/aarch64/0.1.0?bundle=deb");
    assert_eq!(status, 200);
    assert_eq!(up["version"], "0.2.0");
    assert_eq!(up["signature"], "ZGVi");
    assert_eq!(
        up["url"],
        "https://relay.example/get/app/agent-relay_0.2.0_arm64.deb"
    );
    let (_, up) = get("/v2/update/linux/aarch64/0.1.0?bundle=appimage");
    assert_eq!(
        up["url"],
        "https://relay.example/get/app/agent-relay_0.2.0_aarch64.AppImage"
    );
    let (_, up) = get("/v2/update/linux/aarch64/0.1.0");
    assert_eq!(
        up["signature"], "c2ln",
        "no bundle: the {{target}}-{{arch}} entry"
    );
    let (status, _) = get("/v2/update/linux/aarch64/0.2.0?bundle=deb");
    assert_eq!(status, 204, "up to date");
    let (status, _) = get("/v2/update/linux/aarch64/0.3.0");
    assert_eq!(status, 204, "newer than the release");
    let (status, _) = get("/v2/update/linux/x86_64/0.1.0");
    assert_eq!(
        status, 204,
        "a platform whose file is missing is not offered"
    );
    let (status, _) = get("/v2/update/linux/aarch64/0.1.0?bundle=rpm");
    assert_eq!(
        status, 200,
        "an unsigned entry is dropped; the plain entry answers"
    );
    let (status, _) = get("/v2/update/linux/aarch64/garbage");
    assert_eq!(status, 404);
    // Windows: the NSIS installer is the update, as the Tauri updater asks for it.
    for path in [
        "/v2/update/windows/x86_64/0.1.0?bundle=nsis",
        "/v2/update/windows/x86_64/0.1.0",
    ] {
        let (status, up) = get(path);
        assert_eq!(status, 200, "{path}");
        assert_eq!(up["signature"], "bnNpcw==", "{path}");
        assert_eq!(
            up["url"],
            "https://relay.example/get/app/agent-relay_0.2.0_x64-setup.exe"
        );
    }
    let (status, _) = get("/v2/update/windows/x86_64/0.2.0?bundle=nsis");
    assert_eq!(status, 204, "up to date on Windows too");

    let (status, manifest) = get("/get/app/latest.json");
    assert_eq!(status, 200);
    assert_eq!(manifest["platforms"].as_object().unwrap().len(), 5);
    assert_eq!(
        manifest["downloads"].as_array().unwrap().len(),
        2,
        "paths are refused"
    );
    let (status, _, body) = gw.call("GET", "/get/app/agent-relay_0.2.0_x64-setup.exe", None, &[]);
    assert_eq!((status, body.as_slice()), (200, b"MZ setup".as_slice()));
    let (status, head, body) = gw.call("GET", "/get/app/agent-relay_0.2.0_arm64.deb", None, &[]);
    assert_eq!(status, 200);
    assert_eq!(body, b"deb bytes");
    assert!(head.to_ascii_lowercase().contains("attachment"));
    for path in [
        "/get/app/secret.key",
        "/get/app/..%2Fsecret.key",
        "/get/app/../secret.key",
    ] {
        let (status, _, body) = gw.call("GET", path, None, &[]);
        assert_ne!(body, b"never served", "{path}");
        assert_ne!(status, 200, "{path}");
    }
    let release = &gw.state()["v2"]["release"];
    assert_eq!(release["version"], "0.2.0");
}

// --- Error reports, log shipping and log uploads (M6) ------------------------------------

/// A stand-in for Bugsink (Sentry's envelope endpoint) and VictoriaLogs (`/insert/jsonline`):
/// records every request's path and body and answers 200.
#[derive(Clone, Default)]
struct Collector {
    seen: Seen,
}

/// Each request's path and body.
type Seen = std::sync::Arc<std::sync::Mutex<Vec<(String, Vec<u8>)>>>;

impl Collector {
    fn start() -> (Collector, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let c = Collector::default();
        let seen = c.seen.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let seen = seen.clone();
                std::thread::spawn(move || serve_collector(conn, &seen));
            }
        });
        (c, port)
    }

    /// Bodies of requests whose path contains `path`, as text.
    fn bodies(&self, path: &str) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p.contains(path))
            .map(|(_, b)| String::from_utf8_lossy(b).to_string())
            .collect()
    }

    /// Waits until a body at `path` contains every one of `needles`; returns it.
    fn wait_for(&self, path: &str, needles: &[&str], wait: Duration) -> String {
        let until = Instant::now() + wait;
        loop {
            if let Some(b) = self
                .bodies(path)
                .into_iter()
                .find(|b| needles.iter().all(|n| b.contains(n)))
            {
                return b;
            }
            assert!(
                Instant::now() < until,
                "nothing at {path} with {needles:?}; got {:?}",
                self.bodies(path)
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn everything(&self) -> String {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(p, b)| format!("{p}\n{}\n", String::from_utf8_lossy(b)))
            .collect()
    }
}

fn serve_collector(mut conn: TcpStream, seen: &std::sync::Mutex<Vec<(String, Vec<u8>)>>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 65536];
    loop {
        // One request: head, then a Content-Length or chunked body.
        let head_end = loop {
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i;
            }
            match conn.read(&mut tmp) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
        let path = head.split(' ').nth(1).unwrap_or("").to_string();
        let len: Option<usize> = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse().ok());
        let chunked = head.contains("transfer-encoding: chunked");
        let mut body_start = head_end + 4;
        let body = if chunked {
            loop {
                if buf[body_start..].windows(5).any(|w| w == b"0\r\n\r\n") {
                    break;
                }
                match conn.read(&mut tmp) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                }
            }
            let end = buf[body_start..]
                .windows(5)
                .position(|w| w == b"0\r\n\r\n")
                .unwrap()
                + body_start
                + 5;
            let b = dechunk(&buf[body_start..end]);
            body_start = end;
            b
        } else {
            let len = len.unwrap_or(0);
            while buf.len() < body_start + len {
                match conn.read(&mut tmp) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                }
            }
            let b = buf[body_start..body_start + len].to_vec();
            body_start += len;
            b
        };
        buf.drain(..body_start);
        seen.lock().unwrap().push((path, body));
        let reply =
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
        if conn.write_all(reply).is_err() {
            return;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn request_ids_errors_and_logs_reach_the_trackers() {
    let (store, port) = Collector::start();
    let dsn = format!("http://0123456789abcdef0123456789abcdef@127.0.0.1:{port}/1");
    let logs = format!("http://127.0.0.1:{port}/insert/jsonline");
    let gw = Gateway::start(
        "obs",
        &[("RELAY_SENTRY_DSN", &dsn), ("RELAY_LOG_URL", &logs)],
    );
    let c = gw.consumer("Ada");
    let d = gw.donor("Desk");

    // The welcome says error reports are taken.
    let (welcome, mut cc) = hello(gw.port, &c.id, &c.key, VERSION, 0).await.welcomed();
    assert!(matches!(welcome, Control::Welcome { errors: true, .. }));
    let mut da = sharing(&gw, &d, 1).await;

    // The app's request id travels to the donor and is in every log line about the request.
    let rid = protocol::new_request_id();
    let id = cc.req_with(&codex_body("hello"), rid.clone()).await;
    let Msg::Text(Control::Job {
        id: wid,
        rid: job_rid,
        ..
    }) = da
        .expect("job", 10 * SECOND, |m| {
            matches!(m, Msg::Text(Control::Job { .. }))
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(job_rid.as_deref(), Some(rid.as_str()));
    // The body frames, then the answer.
    let _ = da.next(SECOND).await;
    da.answer(wid, COMPLETED).await;
    let (status, _, end) = cc.response(id, 10 * SECOND).await;
    assert_eq!((status, end), (200, End::Done));
    let rid_field = format!("\"rid\":\"{rid}\"");
    let line = store.wait_for(
        "/insert/jsonline",
        &[&rid_field, "\"phase\":\"done\"", "\"service\":\"gateway\""],
        10 * SECOND,
    );
    assert!(line.contains("\"time\":\""), "{line}");
    for phase in ["received", "routed", "done"] {
        store.wait_for(
            "/insert/jsonline",
            &[&rid_field, &format!("\"phase\":\"{phase}\"")],
            5 * SECOND,
        );
    }

    // A forced gateway error reaches the tracker with its request id, and no admin token.
    let (status, got) = gw.json("POST", "/api/test-error", json!({}));
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["errors"], true);
    let test_rid = got["rid"].as_str().unwrap().to_string();
    let envelope = store.wait_for("/api/1/envelope", &[&test_rid, "request_id"], 10 * SECOND);
    assert!(
        envelope.contains("Test error from the dashboard"),
        "{envelope}"
    );
    // ... and the log line with the same id.
    store.wait_for(
        "/insert/jsonline",
        &[
            "\"event\":\"test_error\"",
            &format!("\"rid\":\"{test_rid}\""),
        ],
        10 * SECOND,
    );

    // An app's error report: scrubbed again, tagged with the device, sent on.
    let secret = "sk-ant-oat01-abcdefghijklmnopqrstuvwxyz0123456789";
    let report = json!({
        "event_id": "0123456789abcdef0123456789abcdef",
        "level": "error",
        "message": format!("login {secret} failed for ada@example.com in /home/ada/project"),
        "server_name": "adas-laptop",
        "user": {"ip_address": "203.0.113.7"},
        "request": {"url": "http://127.0.0.1:14788/anthropic/v1/messages", "headers": {"authorization": "Bearer x"}},
        "tags": {"request_id": rid, "token": secret},
        "extra": {"api_key": secret},
    });
    cc.send(&Control::ErrorReport { event: report }).await;
    let forwarded = store.wait_for(
        "/api/1/envelope",
        &[&rid, "\"source\":\"app\"", &c.id],
        10 * SECOND,
    );
    for bad in [
        secret,
        "ada@example.com",
        "/home/ada",
        "adas-laptop",
        "203.0.113.7",
        "Bearer x",
    ] {
        assert!(
            !forwarded.contains(bad),
            "{bad} reached the tracker: {forwarded}"
        );
    }

    // Nothing the gateway sent anywhere holds the admin token or a device key.
    let all = store.everything();
    assert!(!all.contains(ADMIN));
    assert!(!all.contains(secret));
    assert!(!all.contains(&c.key.public_b64()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_field_is_named_scrubbed_and_its_flag_can_be_dismissed() {
    let (store, port) = Collector::start();
    let logs = format!("http://127.0.0.1:{port}/insert/jsonline");
    let gw = Gateway::start("refused", &[("RELAY_LOG_URL", &logs)]);
    let c = gw.consumer("Ada");
    let mut cc = connect(&gw, &c).await;

    // A key name that holds a secret, escape codes, non-ASCII and far too many characters.
    let secret = "sk-ant-oat01-abcdefghijklmnopqrstuvwxyz0123456789";
    let key = format!("{secret}\u{1b}[2J\u{e9}{}", "x".repeat(200));
    let mut body = json!({"model": "gpt-5", "instructions": "hi", "input": [], "stream": true});
    body[&key] = json!("the value is never logged");
    let rid = protocol::new_request_id();
    let id = cc.req_with(body.to_string().as_bytes(), rid.clone()).await;
    let (status, _, _) = cc.response(id, 10 * SECOND).await;
    assert_eq!(status, 400);

    let rid_field = format!("\"rid\":\"{rid}\"");
    let lines = store.wait_for(
        "/insert/jsonline",
        &[&rid_field, "\"event\":\"request_refused\""],
        10 * SECOND,
    );
    let line: Value = lines
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|l| l["event"] == "request_refused" && l["rid"] == rid.as_str())
        .unwrap();
    assert_eq!(line["why"], "field", "{line}");
    let detail = line["detail"].as_str().unwrap();
    assert!(
        !detail.is_empty()
            && detail.chars().count() <= 60
            && detail.chars().all(|c| c.is_ascii_graphic() || c == ' '),
        "{detail:?}"
    );
    assert!(
        !lines.contains(secret) && !lines.contains("never logged"),
        "{lines}"
    );

    // A plain unknown field is named as it is.
    let mut body = json!({"model": "gpt-5", "instructions": "hi", "input": [], "stream": true});
    body["safeguards"] = json!({"x": 1});
    let rid = protocol::new_request_id();
    let id = cc.req_with(body.to_string().as_bytes(), rid.clone()).await;
    let _ = cc.response(id, 10 * SECOND).await;
    store.wait_for(
        "/insert/jsonline",
        &[&format!("\"rid\":\"{rid}\""), "\"detail\":\"safeguards\""],
        10 * SECOND,
    );

    // The flags: recent, scrubbed, and gone once dismissed.
    let state = gw.state();
    let me = state["consumers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "Ada")
        .unwrap()
        .clone();
    assert_eq!(me["recent_flags"], 2, "{me}");
    assert_eq!(me["budget_reached"], Value::Null, "{me}");
    assert!(!me.to_string().contains(secret), "{me}");
    let consumer_id = me["id"].as_str().unwrap();
    let path = format!("/api/consumers/{consumer_id}/flags/dismiss");
    let (status, _, _) = gw.call("POST", &path, Some(b"{}"), &[("Cookie", gw.cookie.clone())]);
    assert_eq!(status, 415, "a dismiss needs JSON");
    let (status, got) = gw.json("POST", &path, json!({}));
    assert_eq!(status, 200, "{got}");
    assert_eq!(
        (&got["consumer"]["flags"], &got["consumer"]["recent_flags"]),
        (&json!([]), &json!(0)),
        "{got}"
    );
    let (status, _) = gw.json("POST", "/api/consumers/csm_000000/flags/dismiss", json!({}));
    assert_eq!(status, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn log_uploads_need_a_token_and_reach_the_admin() {
    let gw = Gateway::start("logs", &[]);
    let c = gw.consumer("Ada");

    // Offline: nothing to ask.
    let (status, _) = gw.json("POST", &format!("/api/devices/{}/logs", c.id), json!({}));
    assert_eq!(status, 409);
    let (status, _) = gw.json("POST", "/api/devices/dev_nope/logs", json!({}));
    assert_eq!(status, 404);

    // The admin asks; the app gets a one-use token.
    let mut cc = connect(&gw, &c).await;
    let (status, asked) = gw.json("POST", &format!("/api/devices/{}/logs", c.id), json!({}));
    assert_eq!(status, 202, "{asked}");
    let Msg::Text(Control::LogsRequest { upload_id, token }) = cc
        .expect("logs_request", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::LogsRequest { .. }))
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(asked["upload_id"], upload_id);
    assert!(token.starts_with("lgt_"));

    let mut zip = b"PK\x03\x04".to_vec();
    zip.extend((0..100_000u32).map(|i| (i % 251) as u8));
    let total = zip.len().to_string();
    let put = |tok: &str, offset: usize, chunk: &[u8]| {
        gw.call(
            "POST",
            "/v2/logs",
            Some(chunk),
            &[
                ("Authorization", format!("Bearer {tok}")),
                ("X-Relay-Offset", offset.to_string()),
                ("X-Relay-Total", total.clone()),
                ("Content-Type", "application/zip".into()),
            ],
        )
    };
    // No token, a wrong token, a wrong offset.
    assert_eq!(put("lgt_wrong", 0, &zip[..10]).0, 401);
    let (status, _, _) = gw.call("POST", "/v2/logs", Some(&zip[..10]), &[]);
    assert_eq!(status, 401);
    let (status, _, body) = put(&token, 5, &zip[..10]);
    assert_eq!(status, 409);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["received"],
        0
    );
    // Two chunks.
    let (status, _, body) = put(&token, 0, &zip[..60_000]);
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let (status, _, body) = put(&token, 60_000, &zip[60_000..]);
    assert_eq!(status, 200);
    let done: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(done["done"], true);
    // The token is used up.
    assert_eq!(put(&token, 0, &zip[..10]).0, 401);

    let state = gw.state();
    let listed = &state["v2"]["logs"][0];
    assert_eq!(listed["id"], upload_id);
    assert_eq!(listed["device_id"], c.id.as_str());
    assert_eq!(listed["by"], "admin");
    assert_eq!(listed["bytes"], zip.len());
    let url = listed["url"].as_str().unwrap();
    let (status, head, body) = gw.call("GET", url, None, &[("Cookie", gw.cookie.clone())]);
    assert_eq!(status, 200);
    assert!(head.to_ascii_lowercase().contains("application/zip"));
    assert_eq!(body, zip);
    // Only for the admin.
    assert_eq!(gw.call("GET", url, None, &[]).0, 401);
    let data = scratch_files(&gw, "logs");
    assert!(
        data.iter()
            .any(|(n, mode)| n.ends_with(".zip") && *mode == 0o600),
        "{data:?}"
    );

    // The person pressed Send logs: the same, by the app's own offer, at most every 30 s.
    cc.send(&Control::LogsOffer {}).await;
    let Msg::Text(Control::LogsRequest { token: t2, .. }) = cc
        .expect("logs_request", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::LogsRequest { .. }))
        })
        .await
    else {
        unreachable!()
    };
    cc.send(&Control::LogsOffer {}).await;
    assert!(
        cc.next(2 * SECOND)
            .await
            .is_none_or(|m| !matches!(m, Msg::Text(Control::LogsRequest { .. }))),
        "a second offer within 30 s is ignored"
    );
    // Not a zip: refused.
    let (status, _, _) = gw.call(
        "POST",
        "/v2/logs",
        Some(b"hello"),
        &[
            ("Authorization", format!("Bearer {t2}")),
            ("X-Relay-Offset", "0".into()),
            ("X-Relay-Total", "5".into()),
        ],
    );
    assert_eq!(status, 400);
    // Too large: refused before reading.
    let (status, _, _) = gw.call(
        "POST",
        "/v2/logs",
        Some(b"PK"),
        &[
            ("Authorization", format!("Bearer {t2}")),
            ("X-Relay-Offset", "0".into()),
            (
                "X-Relay-Total",
                (protocol::messages::MAX_LOG_UPLOAD + 1).to_string(),
            ),
        ],
    );
    assert_eq!(status, 413);

    // The admin deletes it.
    let (status, _) = gw.json("DELETE", url, json!({}));
    assert_eq!(status, 204);
    assert_eq!(gw.state()["v2"]["logs"].as_array().unwrap().len(), 0);
    assert_eq!(
        gw.call("GET", url, None, &[("Cookie", gw.cookie.clone())])
            .0,
        404
    );
}

/// Files in the gateway's data folder `sub`, with their modes (0o600 where files have no
/// mode: the gateway is built for Linux, and Windows only runs these tests).
fn scratch_files(gw: &Gateway, sub: &str) -> Vec<(String, u32)> {
    #[cfg(unix)]
    let mode = |e: &std::fs::DirEntry| {
        use std::os::unix::fs::PermissionsExt as _;
        e.metadata().unwrap().permissions().mode() & 0o777
    };
    #[cfg(not(unix))]
    let mode = |_: &std::fs::DirEntry| 0o600;
    std::fs::read_dir(gw.data.join(sub))
        .map(|d| {
            d.flatten()
                .map(|e| (e.file_name().to_string_lossy().to_string(), mode(&e)))
                .collect()
        })
        .unwrap_or_default()
}

/// `relay account check`: a request with `x-relay-check: client` learns whether the gateway
/// accepts its client (RELAY_CODEX_CLIENTS for apps that run `codex app-server`), and is never
/// routed, counted or flagged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_checks_spend_nothing() {
    let gw = Gateway::start("check", &[("RELAY_CODEX_CLIENTS", "T3 Code")]);
    // The gateway serves no skill: the app keeps it in its own folder.
    assert_ne!(gw.call("GET", "/get/skill", None, &[]).0, 200);

    let c = gw.consumer("Ada");
    let d = gw.donor("Desk");
    let mut da = sharing(&gw, &d, 1).await;
    let mut cc = connect(&gw, &c).await;
    let check = |name: &'static str| {
        [
            ("content-type", "application/json"),
            ("x-relay-check", "client"),
            ("originator", name),
        ]
    };
    let ua = |name: &str| format!("{name}/0.1.0 (relay account check)");
    let mut answers = Vec::new();
    for (name, want) in [("T3 Code", 200), ("codex_exec", 200), ("Other App", 403)] {
        let agent = ua(name);
        let mut h = check(name).to_vec();
        h.push(("user-agent", &agent));
        let id = cc.req_raw(Provider::Codex, "/responses", &h, b"{}").await;
        let (status, body, end) = cc.response(id, 10 * SECOND).await;
        assert_eq!((status, end), (want, End::Done), "{name}");
        answers.push(serde_json::from_slice::<Value>(&body).unwrap());
    }
    assert_eq!(
        answers[0],
        json!({"ok": true, "provider": "codex", "client": "T3 Code"})
    );
    assert_eq!(
        answers[2]["error"]["message"],
        "This route only serves the Codex client."
    );
    let claude = [
        ("content-type", "application/json"),
        ("x-relay-check", "client"),
        (
            "user-agent",
            "claude-cli/0.1.0 (external, relay account check)",
        ),
        ("x-app", "cli"),
    ];
    let id = cc
        .req_raw(Provider::Claude, "/v1/messages", &claude, b"{}")
        .await;
    assert_eq!(cc.response(id, 10 * SECOND).await.0, 200);

    // Nothing reached the donor, and the consumer has no refusal, flag or use from it.
    assert!(da
        .next(2 * SECOND)
        .await
        .is_none_or(|m| !matches!(m, Msg::Text(Control::Job { .. }))));
    let state = gw.state();
    let ada = state["consumers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "Ada")
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(ada["flag_count"], 0, "{ada}");
    assert!(!ada.to_string().contains("refused_client"), "{ada}");

    // Without the header the same empty body is refused as a request: the client first.
    let agent = ua("Other App");
    let id = cc
        .req_raw(
            Provider::Codex,
            "/responses",
            &[("originator", "Other App"), ("user-agent", &agent)],
            b"{}",
        )
        .await;
    assert_eq!(cc.response(id, 10 * SECOND).await.0, 403);
    cc.close().await;
    da.close().await;
}

// --- Slack alerts (M9) ----------------------------------------------------------------------

const SLACK_TOKEN: &str = concat!("xoxb-", "1111111111-2222222222-SlackStandInTokenValue");

/// One request the stand-in Slack API saw: method, path with query, Authorization, body.
#[derive(Clone, Debug)]
struct SlackCall {
    path: String,
    auth: String,
    body: Value,
}

/// A stand-in for Slack's Web API: `chat.postMessage` and `users.list` in two pages. It
/// answers `invalid_auth` to any other bearer token, and `channel_not_found` to posts while
/// `fail` is set.
#[derive(Clone, Default)]
struct StandInSlack {
    calls: std::sync::Arc<std::sync::Mutex<Vec<SlackCall>>>,
    fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl StandInSlack {
    fn start() -> (StandInSlack, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let s = StandInSlack::default();
        let me = s.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let me = me.clone();
                std::thread::spawn(move || me.serve(conn));
            }
        });
        (s, port)
    }

    fn serve(&self, mut conn: TcpStream) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 65536];
        loop {
            let head_end = loop {
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i;
                }
                match conn.read(&mut tmp) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                }
            };
            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            let path = head.split(' ').nth(1).unwrap_or("").to_string();
            let header = |name: &str| {
                head.lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
                    })
                    .unwrap_or_default()
            };
            let len: usize = header("content-length").parse().unwrap_or(0);
            let start = head_end + 4;
            while buf.len() < start + len {
                match conn.read(&mut tmp) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                }
            }
            let body = serde_json::from_slice(&buf[start..start + len]).unwrap_or(Value::Null);
            buf.drain(..start + len);
            let auth = header("authorization");
            self.calls.lock().unwrap().push(SlackCall {
                path: path.clone(),
                auth: auth.clone(),
                body,
            });
            // An incoming webhook: no Authorization, plain `ok` (or Slack's 404 while failing).
            if path.starts_with("/services/") {
                let (status, text) = if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                    ("404 Not Found", "no_service")
                } else {
                    ("200 OK", "ok")
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{text}",
                    text.len()
                );
                if conn.write_all(reply.as_bytes()).is_err() {
                    return;
                }
                continue;
            }
            let answer = if auth != format!("Bearer {SLACK_TOKEN}") {
                json!({"ok": false, "error": "invalid_auth"})
            } else if path.starts_with("/api/chat.postMessage") {
                if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                    json!({"ok": false, "error": "channel_not_found"})
                } else {
                    json!({"ok": true, "channel": "C0TEST", "ts": "1.2"})
                }
            } else if path.starts_with("/api/users.list") && path.contains("cursor=next%3D") {
                json!({"ok": true, "members": [
                    {"id": "U0BO", "name": "bo", "profile": {"display_name": "Bo", "real_name": "Bo Chen"}},
                    {"id": "U0SAM1", "name": "sam.k", "profile": {"display_name": "Sam", "real_name": "Sam K"}},
                ], "response_metadata": {"next_cursor": ""}})
            } else if path.starts_with("/api/users.list") {
                json!({"ok": true, "members": [
                    {"id": "U0ANA", "name": "ana", "profile": {"display_name": "Ana", "real_name": "Ana Lima"}},
                    {"id": "U0SAM2", "name": "sam.r", "profile": {"display_name": "Sam", "real_name": "Sam R"}},
                ], "response_metadata": {"next_cursor": "next="}})
            } else {
                json!({"ok": false, "error": "unknown_method"})
            };
            let text = answer.to_string();
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{text}",
                text.len()
            );
            if conn.write_all(reply.as_bytes()).is_err() {
                return;
            }
        }
    }

    fn calls(&self) -> Vec<SlackCall> {
        self.calls.lock().unwrap().clone()
    }

    /// The texts posted to the channel so far (by the bot or through the webhook).
    fn posts(&self) -> Vec<String> {
        self.calls()
            .iter()
            .filter(|c| {
                c.path.starts_with("/api/chat.postMessage") || c.path.starts_with("/services/")
            })
            .filter_map(|c| c.body["text"].as_str().map(String::from))
            .collect()
    }

    /// Waits for a post that contains `needle`; returns it.
    fn wait_post(&self, needle: &str) -> String {
        let until = Instant::now() + 10 * SECOND;
        loop {
            if let Some(p) = self.posts().into_iter().find(|p| p.contains(needle)) {
                return p;
            }
            assert!(
                Instant::now() < until,
                "no post with {needle:?}; got {:?}",
                self.posts()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Gateway {
    /// A device of `person` from an invite of its own.
    fn member(&self, person: &str, name: &str, invite: Value) -> Device {
        let mut body = invite;
        body["person"] = json!(person);
        body["name"] = json!(name);
        let token = self.invite(body);
        self.join(&token, name).expect("joins")
    }
}

/// The status of an app that is not sharing, with the logins it could not renew.
fn renew_status(failed: Vec<Provider>) -> Control {
    Control::Status {
        logins: vec![],
        slots: 1,
        owner: Value::Null,
        version: VERSION.into(),
        share: false,
        renew_failed: failed,
        pool: false,
        accounts: Vec::new(),
    }
}

/// The `alerts` of the next `welcome` on the socket.
async fn next_alerts(ws: &mut Ws) -> protocol::messages::Alerts {
    let Msg::Text(Control::Welcome { alerts, .. }) = ws
        .expect("welcome", 10 * SECOND, |m| {
            matches!(m, Msg::Text(Control::Welcome { .. }))
        })
        .await
    else {
        unreachable!()
    };
    alerts.expect("alerts in the welcome")
}

/// Sends `ask_donors` and returns the `ask_donors_result`.
async fn ask(ws: &mut Ws) -> (protocol::messages::AskOutcome, Option<i64>, Option<i64>) {
    ws.send(&Control::AskDonors {}).await;
    let Msg::Text(Control::AskDonorsResult {
        outcome,
        retry_at,
        muted_until,
    }) = ws
        .expect("ask_donors_result", 15 * SECOND, |m| {
            matches!(m, Msg::Text(Control::AskDonorsResult { .. }))
        })
        .await
    else {
        unreachable!()
    };
    (outcome, retry_at, muted_until)
}

#[tokio::test(flavor = "multi_thread")]
async fn slack_alerts_ask_donors_and_report_logins_once() {
    use protocol::messages::AskOutcome;
    let (slack, slack_port) = StandInSlack::start();
    let (store, store_port) = Collector::start();
    let api = format!("http://127.0.0.1:{slack_port}/api");
    let logs = format!("http://127.0.0.1:{store_port}/insert/jsonline");
    let gw = Gateway::start(
        "slack",
        &[
            ("RELAY_SLACK_BOT_TOKEN", SLACK_TOKEN),
            ("RELAY_SLACK_CHANNEL", "C0TEST"),
            ("RELAY_SLACK_API", &api),
            ("RELAY_LOG_URL", &logs),
            ("RELAY_SLACK_RENEW_GRACE", "1"),
        ],
    );
    let codex = json!({"shares": {"codex": {"5h": 90, "week": 90}}});
    let claude = json!({"shares": {"claude": {"5h": 90, "week": 90}}});
    let ana = gw.member("Ana", "Ana laptop", json!({"uses": true}));
    let dee = gw.member("Dee", "Dee laptop", json!({"uses": true}));
    let bo = gw.member("Bo", "Desk <!channel>", codex);
    let cy = gw.member("Cy", "Cy PC", claude);
    let only_shares = gw.member(
        "Eve",
        "Eve PC",
        json!({"shares": {"codex": {"5h": 10, "week": 10}}}),
    );

    // Slack users: a name on the second page of users.list, a member id as it is, and the
    // refusals.
    let (status, got) = gw.json(
        "POST",
        "/api/slack/user",
        json!({"person": "Bo", "user": "@BO"}),
    );
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["slack"]["user_id"], "U0BO");
    assert_eq!(got["slack"]["user_name"], "Bo");
    let lists: Vec<SlackCall> = slack
        .calls()
        .into_iter()
        .filter(|c| c.path.starts_with("/api/users.list"))
        .collect();
    assert_eq!(lists.len(), 2, "both pages read: {lists:?}");
    assert!(lists[1].path.contains("cursor=next%3D"), "{lists:?}");
    assert!(lists
        .iter()
        .all(|c| c.auth == format!("Bearer {SLACK_TOKEN}")));
    let (status, got) = gw.json(
        "POST",
        "/api/slack/user",
        json!({"person": "Cy", "user": "U0CY00"}),
    );
    assert_eq!(
        (status, got["slack"]["user_id"].clone()),
        (200, json!("U0CY00"))
    );
    let (status, got) = gw.json(
        "POST",
        "/api/slack/user",
        json!({"person": "Dee", "user": "sam"}),
    );
    assert_eq!(status, 409, "two people are called Sam: {got}");
    let (status, _) = gw.json(
        "POST",
        "/api/slack/user",
        json!({"person": "Dee", "user": "nobody"}),
    );
    assert_eq!(status, 404);
    let (status, _) = gw.json(
        "POST",
        "/api/slack/user",
        json!({"person": "Zed", "user": "ana"}),
    );
    assert_eq!(status, 404, "not a person of this relay");
    let (status, _, _) = gw.call(
        "POST",
        "/api/slack/user",
        Some(br#"{"person":"Bo","user":"bo"}"#),
        &[("Cookie", gw.cookie.clone())],
    );
    assert_eq!(status, 415, "JSON only");

    // Ana's app learns about Slack in its welcome.
    let (welcome, mut a1) = hello(gw.port, &ana.id, &ana.key, VERSION, 0)
        .await
        .welcomed();
    let Control::Welcome {
        alerts: Some(alerts),
        ..
    } = welcome
    else {
        panic!("no alerts in the welcome");
    };
    assert!(alerts.slack && alerts.allowed && !alerts.muted && alerts.next_at.is_none());
    // Bo's computer is connected and not sharing; Cy's is not connected.
    let mut b1 = connect(&gw, &bo).await;
    b1.send(&renew_status(vec![])).await;

    // Ana asks: Slack has the message, with Bo and Cy mentioned, and Bo's app is told.
    let t0 = now();
    assert_eq!(ask(&mut a1).await.0, AskOutcome::Sent);
    let post = slack.wait_post("Ana asks donors");
    assert_eq!(
        post,
        "Ana asks donors to come online: no Codex or Claude donor is free right now. <@U0BO> <@U0CY00>"
    );
    let call = slack
        .calls()
        .into_iter()
        .find(|c| c.path.starts_with("/api/chat.postMessage"))
        .unwrap();
    assert_eq!(call.auth, format!("Bearer {SLACK_TOKEN}"));
    assert_eq!(call.body["channel"], "C0TEST");
    let Msg::Text(Control::Notice { text, .. }) = b1
        .expect("come_online", 10 * SECOND, |m| {
            matches!(
                m,
                Msg::Text(Control::Notice {
                    kind: protocol::messages::NoticeKind::ComeOnline,
                    ..
                })
            )
        })
        .await
    else {
        unreachable!()
    };
    assert!(text.starts_with("Ana asks donors to come online"), "{text}");
    // A second ask within 12 hours, from a new socket: the cooldown, nothing posted. The
    // welcome already says when the next one is possible.
    let (welcome, mut a2) = hello(gw.port, &ana.id, &ana.key, VERSION, 0)
        .await
        .welcomed();
    let Control::Welcome {
        alerts: Some(alerts),
        ..
    } = welcome
    else {
        panic!("no alerts in the welcome");
    };
    let next = alerts.next_at.expect("a cooldown");
    assert!(!alerts.muted && alerts.allowed);
    assert!((next - (t0 + 43200)).abs() <= 5, "{next}");
    let (outcome, retry_at, _) = ask(&mut a2).await;
    assert_eq!((outcome, retry_at), (AskOutcome::Cooldown, Some(next)));
    // The same socket again at once: held back by the socket's own guard.
    assert_eq!(ask(&mut a2).await.0, AskOutcome::Cooldown);
    assert_eq!(slack.posts().len(), 1);

    // The admin mutes Ana for 24 hours, then until turned back on, then turns it off.
    let (status, got) = gw.json(
        "POST",
        "/api/slack/mute",
        json!({"person": "Ana", "mute": "24h"}),
    );
    assert_eq!(status, 200, "{got}");
    let until = got["slack"]["muted_until"].as_i64().unwrap();
    assert!((until - (now() + 86400)).abs() <= 5);
    let a = next_alerts(&mut a1).await;
    assert!(a.muted && a.muted_until == Some(until));
    let mut a3 = connect(&gw, &ana).await;
    assert_eq!(ask(&mut a3).await, (AskOutcome::Muted, None, Some(until)));
    let (status, got) = gw.json(
        "POST",
        "/api/slack/mute",
        json!({"person": "Ana", "mute": "on"}),
    );
    assert_eq!((status, got["slack"]["muted"].clone()), (200, json!(true)));
    assert_eq!(got["slack"]["muted_until"], Value::Null);
    let mut a4 = connect(&gw, &ana).await;
    assert_eq!(ask(&mut a4).await, (AskOutcome::Muted, None, None));
    let (status, _) = gw.json(
        "POST",
        "/api/slack/mute",
        json!({"person": "Ana", "mute": "off"}),
    );
    assert_eq!(status, 200);
    let (status, _) = gw.json(
        "POST",
        "/api/slack/mute",
        json!({"person": "Ana", "mute": "forever"}),
    );
    assert_eq!(status, 400);
    let mut a5 = connect(&gw, &ana).await;
    assert_eq!(
        ask(&mut a5).await.0,
        AskOutcome::Cooldown,
        "unmuted, still cooling down"
    );

    // A computer that only shares may not ask.
    let mut e1 = connect(&gw, &only_shares).await;
    assert_eq!(ask(&mut e1).await.0, AskOutcome::NotAllowed);

    // Slack refuses Dee's message: Dee's ask is not counted, and the next one goes out.
    slack.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut d1 = connect(&gw, &dee).await;
    assert_eq!(ask(&mut d1).await.0, AskOutcome::Failed);
    slack.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    let mut d2 = connect(&gw, &dee).await;
    assert_eq!(ask(&mut d2).await.0, AskOutcome::Sent);
    slack.wait_post("Dee asks donors");

    // The admin's button skips the cooldown but not a double click.
    let (status, got) = gw.json("POST", "/api/slack/ask", json!({}));
    assert_eq!(
        (status, got["outcome"].clone()),
        (200, json!("sent")),
        "{got}"
    );
    slack.wait_post("The relay admin asks donors");
    let (status, got) = gw.json("POST", "/api/slack/ask", json!({}));
    assert_eq!((status, got["outcome"].clone()), (429, json!("cooldown")));
    assert!(gw.state()["v2"]["slack"]["admin_next_at"]
        .as_i64()
        .is_some());

    // Cy's Claude login is renewed by Cy's own Claude Code within the grace: no message.
    let renew = renew_status;
    let mut c1 = connect(&gw, &cy).await;
    c1.send(&renew(vec![Provider::Claude])).await;
    c1.send(&renew(vec![])).await;

    // Bo's Codex login could not be renewed: one message after the grace, with Bo mentioned
    // and the computer's name escaped, and a notice on Bo's computer. Failing again soon
    // after posts nothing.
    b1.send(&renew(vec![Provider::Codex])).await;
    let post = slack.wait_post("could not renew");
    assert_eq!(
        post,
        "<@U0BO>, Agent Relay could not renew your Codex login on Desk &lt;!channel&gt;, so it is not shared for now. Open Codex once on that computer to sign in again."
    );
    b1.expect("login_not_renewed", 10 * SECOND, |m| {
        matches!(
            m,
            Msg::Text(Control::Notice {
                kind: protocol::messages::NoticeKind::LoginNotRenewed,
                ..
            })
        )
    })
    .await;
    b1.send(&renew(vec![])).await;
    b1.send(&renew(vec![Provider::Codex])).await;
    let mut b2 = connect(&gw, &bo).await;
    b2.send(&renew(vec![])).await;
    b2.send(&renew(vec![Provider::Codex])).await;
    std::thread::sleep(2 * SECOND);
    let renewals = slack
        .posts()
        .into_iter()
        .filter(|p| p.contains("could not renew"))
        .count();
    assert_eq!(renewals, 1, "{:?}", slack.posts());
    drop(c1);

    // The dashboard sees whether Slack is on and each person's state, never the token; the
    // state file and the log hold no token either.
    let state = gw.state();
    let s = &state["v2"]["slack"];
    assert_eq!(s["enabled"], true);
    assert_eq!(s["people"]["Bo"]["user_id"], "U0BO");
    assert_eq!(s["people"]["Ana"]["next_at"], json!(next));
    assert!(!state.to_string().contains(SLACK_TOKEN));
    let saved = std::fs::read_to_string(gw.data.join("state.json")).unwrap();
    assert!(saved.contains("\"slack\""), "the cooldown is saved");
    assert!(!saved.contains(SLACK_TOKEN) && !saved.contains("xoxb-"));
    store.wait_for(
        "/insert/jsonline",
        &["\"event\":\"slack_sent\"", "\"kind\":\"login_not_renewed\""],
        10 * SECOND,
    );
    store.wait_for(
        "/insert/jsonline",
        &[
            "\"event\":\"slack_failed\"",
            "\"error\":\"channel_not_found\"",
        ],
        10 * SECOND,
    );
    let all = store.everything();
    assert!(
        !all.contains(SLACK_TOKEN) && !all.contains("xoxb-"),
        "the token reached the log"
    );

    // The sockets end with the test.
    for ws in [a1, a2, a3, a4, a5, b1, b2, d1, d2, e1] {
        ws.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn slack_through_a_webhook_with_or_without_the_token() {
    use protocol::messages::AskOutcome;
    let (slack, port) = StandInSlack::start();
    let secret = "SlackWebhookStandInSecretPart";
    let hook = format!("http://127.0.0.1:{port}/services/T0TEST/B0TEST/{secret}");
    let api = format!("http://127.0.0.1:{port}/api");
    let (store, store_port) = Collector::start();
    let logs = format!("http://127.0.0.1:{store_port}/insert/jsonline");

    // The webhook alone: posts go to it, with no Authorization; names cannot be looked up.
    let gw = Gateway::start(
        "slackhook",
        &[
            ("RELAY_SLACK_WEBHOOK", &hook),
            ("RELAY_SLACK_API", &api),
            ("RELAY_LOG_URL", &logs),
        ],
    );
    let ana = gw.member("Ana", "Ana laptop", json!({"uses": true}));
    let _bo = gw.member(
        "Bo",
        "Bo desk",
        json!({"shares": {"codex": {"5h": 50, "week": 50}}}),
    );
    let (status, got) = gw.json(
        "POST",
        "/api/slack/user",
        json!({"person": "Bo", "user": "bo"}),
    );
    assert_eq!(status, 409, "no token, no lookup: {got}");
    let (status, _) = gw.json(
        "POST",
        "/api/slack/user",
        json!({"person": "Bo", "user": "U0BO"}),
    );
    assert_eq!(status, 200, "a member id is kept as it is");
    let mut a1 = connect(&gw, &ana).await;
    assert_eq!(ask(&mut a1).await.0, AskOutcome::Sent);
    let post = slack.wait_post("Ana asks donors");
    assert!(post.ends_with("<@U0BO>"), "{post}");
    let call = slack
        .calls()
        .into_iter()
        .find(|c| c.path.starts_with("/services/"))
        .expect("a webhook post");
    assert!(call.auth.is_empty(), "no token on a webhook post");
    assert_eq!(call.body["unfurl_links"], false);
    assert!(!slack.calls().iter().any(|c| c.path.starts_with("/api/")));
    // Slack refusing the webhook: a failed ask, logged by status only.
    slack.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let (status, got) = gw.json("POST", "/api/slack/ask", json!({}));
    assert_eq!((status, got["outcome"].clone()), (502, json!("failed")));
    slack.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    store.wait_for(
        "/insert/jsonline",
        &["\"event\":\"slack_failed\"", "\"error\":\"http_404\""],
        10 * SECOND,
    );
    let state = gw.state().to_string();
    let saved = std::fs::read_to_string(gw.data.join("state.json")).unwrap();
    let logged = store.everything();
    for text in [&state, &saved, &logged] {
        assert!(
            !text.contains(secret) && !text.contains("/services/"),
            "the webhook leaked"
        );
    }
    a1.close().await;
    drop(gw);

    // The webhook with the token: posts still go to the webhook; names are looked up.
    let gw = Gateway::start(
        "slackhooktoken",
        &[
            ("RELAY_SLACK_WEBHOOK", &hook),
            ("RELAY_SLACK_BOT_TOKEN", SLACK_TOKEN),
            ("RELAY_SLACK_API", &api),
        ],
    );
    let _bo = gw.member(
        "Bo",
        "Bo desk",
        json!({"shares": {"codex": {"5h": 50, "week": 50}}}),
    );
    let (status, got) = gw.json(
        "POST",
        "/api/slack/user",
        json!({"person": "Bo", "user": "@bo"}),
    );
    assert_eq!(
        (status, got["slack"]["user_id"].clone()),
        (200, json!("U0BO")),
        "{got}"
    );
    let before = slack.posts().len();
    let (status, _) = gw.json("POST", "/api/slack/ask", json!({}));
    assert_eq!(status, 200);
    slack.wait_post("The relay admin asks donors");
    assert_eq!(slack.posts().len(), before + 1);
    assert!(!slack
        .calls()
        .iter()
        .any(|c| c.path.starts_with("/api/chat.postMessage")));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_slack_nothing_is_sent_and_apps_are_told() {
    use protocol::messages::AskOutcome;
    let gw = Gateway::start("noslack", &[]);
    let ana = gw.member("Ana", "Ana laptop", json!({"uses": true}));
    let (welcome, mut a1) = hello(gw.port, &ana.id, &ana.key, VERSION, 0)
        .await
        .welcomed();
    let Control::Welcome {
        alerts: Some(alerts),
        ..
    } = welcome
    else {
        panic!("no alerts in the welcome");
    };
    assert!(!alerts.slack && alerts.allowed);
    assert_eq!(ask(&mut a1).await.0, AskOutcome::NotSetUp);
    let (status, got) = gw.json("POST", "/api/slack/ask", json!({}));
    assert_eq!((status, got["outcome"].clone()), (409, json!("not_set_up")));
    // A member id can be kept without Slack; a name cannot be looked up.
    let (status, _) = gw.json(
        "POST",
        "/api/slack/user",
        json!({"person": "Ana", "user": "U0ANA"}),
    );
    assert_eq!(status, 200);
    let (status, _) = gw.json(
        "POST",
        "/api/slack/user",
        json!({"person": "Ana", "user": "ana"}),
    );
    assert_eq!(status, 409);
    let state = gw.state();
    assert_eq!(state["v2"]["slack"]["enabled"], false);
    assert_eq!(
        state["v2"]["slack"]["people"]["Ana"]["next_at"],
        Value::Null
    );
    a1.close().await;
}

/// The next `pool` message on the socket, as the gateway sent it (text) and decoded.
async fn next_pool(ws: &mut Ws) -> (String, Option<protocol::messages::PoolView>) {
    let until = Instant::now() + 15 * SECOND;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no pool message");
        match tokio::time::timeout(left, ws.sock.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => {
                if let Control::Pool { view } = Control::decode(t.as_str()).unwrap() {
                    return (t.to_string(), view);
                }
            }
            Ok(Some(Ok(_))) => continue,
            other => panic!("socket ended waiting for pool: {other:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pool_shows_in_apps_only_when_the_admin_turns_it_on() {
    let gw = Gateway::start("pool", &[]);
    let ada = gw.member(
        "Ada",
        "Ada desk",
        json!({"shares": {"codex": {"5h": 40, "week": 20}}}),
    );
    let bo = gw.member("Bo", "Bo laptop", json!({"uses": true}));
    // Ada's app is an older one: its status does not ask for `pool`.
    let mut a = sharing(&gw, &ada, 2).await;
    let mut b = connect(&gw, &bo).await;
    b.send(&Control::Status {
        logins: vec![],
        slots: 1,
        owner: Value::Null,
        version: VERSION.into(),
        share: false,
        renew_failed: vec![],
        pool: true,
        accounts: Vec::new(),
    })
    .await;
    // Off by default: one `pool` without a view.
    assert_eq!(next_pool(&mut b).await.1, None);
    assert_eq!(gw.state()["v2"]["pool_view"], false);

    // The admin API: JSON only, a boolean, then on.
    let (status, _, _) = gw.call(
        "POST",
        "/api/pool-view",
        Some(b"{\"on\": true}"),
        &[("Cookie", gw.cookie.clone())],
    );
    assert_eq!(status, 415);
    assert_eq!(
        gw.json("POST", "/api/pool-view", json!({"on": "yes"})).0,
        400
    );
    let (status, got) = gw.json("POST", "/api/pool-view", json!({"on": true}));
    assert_eq!((status, got), (200, json!({"pool_view": true})));
    assert_eq!(gw.state()["v2"]["pool_view"], true);
    let saved = std::fs::read_to_string(gw.data.join("state.json")).unwrap();
    assert!(saved.contains("\"pool_view\": true"), "{saved}");

    let (_, view) = next_pool(&mut b).await;
    let view = view.expect("a view once on");
    let codex = view.agents.iter().find(|x| x.agent == "codex").unwrap();
    assert_eq!(codex.donors.len(), 1, "{view:?}");
    let d = &codex.donors[0];
    assert_eq!((d.name.as_str(), d.device.as_str()), ("Ada", "Ada desk"));
    assert_eq!(d.state, "ready");
    assert!(!d.mine);
    assert_eq!(
        (d.windows.five_hour.share, d.windows.five_hour.left),
        (40.0, 40.0)
    );
    assert_eq!((d.windows.week.share, d.windows.week.left), (20.0, 20.0));
    assert_eq!(
        (codex.pool.five_hour.left, codex.pool.week.left),
        (40.0, 20.0)
    );
    let claude = view.agents.iter().find(|x| x.agent == "claude").unwrap();
    assert!(claude.donors.is_empty());
    let budget = view.budget.expect("Bo uses the pool");
    assert!(budget.hour.limit > 0 && budget.parallel.limit > 0);
    assert_eq!((budget.hour.used, budget.parallel.used), (0, 0));
    let people: Vec<&str> = view.board["people"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["person"].as_str().unwrap())
        .collect();
    assert_eq!(people, ["Ada", "Bo"]);
    assert_eq!(view.board["donors"][0]["name"], "Ada desk");
    assert_eq!(view.board["consumers"][0]["person"], "Bo");

    // A request, so the board has a session and a recent event.
    let id = b.req(&codex_body("hello")).await;
    let (job, _) = a.job(10 * SECOND).await;
    a.answer(job, COMPLETED).await;
    assert_eq!(b.response(id, 10 * SECOND).await.0, 200);
    let (text, view) = loop {
        let (text, view) = next_pool(&mut b).await;
        let v = view.expect("still on");
        if v.board["recent"].as_array().is_some_and(|r| !r.is_empty()) {
            break (text, v);
        }
    };
    let board = &view.board;
    let event = &board["recent"][0];
    assert_eq!(event["phase"], "done");
    assert_eq!(event["consumer_id"], board["consumers"][0]["id"]);
    assert_eq!(event["donor_id"], board["donors"][0]["id"]);
    assert_eq!(board["sessions"][0]["donor_id"], board["donors"][0]["id"]);
    assert!(event.get("model").is_none() && event.get("session").is_none());
    assert_eq!(board["totals"]["requests"], 1);
    assert_eq!(board["models"]["codex"][0]["model"], "gpt-5");

    // Names, states, counts and times only: no ids, keys, addresses or secrets.
    let state = gw.state();
    let mut forbidden: Vec<String> = vec![
        ada.id.clone(),
        bo.id.clone(),
        ada.donor_id(),
        ada.key.public_b64(),
        bo.key.public_b64(),
        ADMIN.into(),
        "127.0.0.1".into(),
        "hello".into(),
    ];
    for c in state["consumers"].as_array().unwrap() {
        forbidden.push(c["id"].as_str().unwrap().into());
    }
    for e in state["recent"].as_array().unwrap() {
        forbidden.push(e["id"].as_str().unwrap().into());
        forbidden.push(e["session"].as_str().unwrap().into());
    }
    for f in &forbidden {
        assert!(!text.contains(f.as_str()), "{f} in {text}");
    }
    for key in [
        "\"ip\"",
        "last_ip",
        "token\"",
        "secret",
        "public_key",
        "invite",
        "slack",
        "detail",
        "\"key\"",
        "\"session\"",
        "\"rid\"",
        "logins",
        "renew_failed",
        "version",
    ] {
        assert!(!text.contains(key), "{key} in {text}");
    }

    // The older app got none of it.
    while let Some(m) = a.next(2 * SECOND).await {
        assert!(!matches!(m, Msg::Text(Control::Pool { .. })), "{m:?}");
        assert!(!matches!(m, Msg::Closed(_)), "{m:?}");
    }

    // Off again: the app is told, and hides the view.
    let (status, _) = gw.json("POST", "/api/pool-view", json!({"on": false}));
    assert_eq!(status, 200);
    assert_eq!(next_pool(&mut b).await.1, None);
    a.close().await;
    b.close().await;
}

/// What a member's device holds (its id, its key, a signature, a socket) opens no admin write
/// route: the pool view is read-only, and every change stays the admin's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_cannot_use_any_admin_write_route() {
    let gw = Gateway::start("device-not-admin", &[]);
    let ada = gw.member(
        "Ada",
        "Ada desk",
        json!({"shares": {"codex": {"5h": 40, "week": 20}}, "uses": true}),
    );
    let (_, invite) = gw.json("POST", "/api/invites", json!({"name": "Cy", "uses": true}));
    let invite_id = invite["invite"]["id"].as_str().unwrap().to_string();
    let state = gw.state();
    let donor = ada.donor_id();
    let consumer = state["v2"]["devices"][0]["consumer_id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut ws = connect(&gw, &ada).await;

    let device = &ada.id;
    let sig = ada.key.sign_join("relay-admin");
    let creds = [
        ("Content-Type", "application/json".to_string()),
        ("Authorization", format!("Bearer v2:{device}")),
        (
            "Cookie",
            format!("relay_admin={device}; relay_device={device}"),
        ),
        ("X-Relay-Device", device.clone()),
        ("X-Relay-Signature", sig),
    ];
    let writes = [
        ("POST", "/api/logout".to_string(), json!({})),
        ("POST", format!("/api/donors/{donor}/pause"), json!({})),
        ("POST", format!("/api/donors/{donor}/resume"), json!({})),
        (
            "POST",
            format!("/api/consumers/{consumer}/limits"),
            json!({"budget": {"hour": 9e9, "day": 9e9, "parallel": 999}}),
        ),
        (
            "POST",
            "/api/invites".into(),
            json!({"name": "Eve", "uses": true}),
        ),
        (
            "POST",
            "/api/min-version".into(),
            json!({"version": "9.0.0", "enforce": "now"}),
        ),
        ("POST", "/api/pool-view".into(), json!({"on": true})),
        ("POST", "/api/relay/pause".into(), json!({"paused": true})),
        (
            "POST",
            "/api/models".into(),
            json!({"provider": "codex", "models": ["gpt-x"]}),
        ),
        ("POST", "/api/slack/ask".into(), json!({})),
        ("POST", "/api/slack/update".into(), json!({})),
        (
            "POST",
            "/api/slack/mute".into(),
            json!({"person": "Ada", "mute": "on"}),
        ),
        (
            "POST",
            "/api/slack/user".into(),
            json!({"person": "Ada", "user": "U0123ABCD"}),
        ),
        ("POST", "/api/test-error".into(), json!({})),
        ("POST", format!("/api/devices/{device}/logs"), json!({})),
        (
            "POST",
            format!("/api/devices/{device}/shares"),
            json!({"shares": {"codex": {"5h": 100, "week": 100}}}),
        ),
        ("DELETE", format!("/api/donors/{donor}"), json!({})),
        ("DELETE", format!("/api/consumers/{consumer}"), json!({})),
        ("DELETE", format!("/api/devices/{device}"), json!({})),
        ("DELETE", format!("/api/invites/{invite_id}"), json!({})),
        (
            "DELETE",
            "/api/logs/logs_0123456789abcdef".into(),
            json!({}),
        ),
    ];
    for (method, path, body) in &writes {
        let body = body.to_string();
        let (status, _, _) = gw.call(method, path, Some(body.as_bytes()), &creds);
        assert_eq!(status, 401, "{method} {path}");
    }
    // Nor the reads that only the admin has.
    for path in ["/api/state", "/api/events"] {
        assert_eq!(gw.call("GET", path, None, &creds[1..]).0, 401, "{path}");
    }

    // Nothing changed.
    let after = gw.state();
    for key in ["invites", "min_version", "pool_view"] {
        assert_eq!(after["v2"][key], state["v2"][key], "{key}");
    }
    let devices = |s: &Value| -> Vec<Value> {
        s["v2"]["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| json!([d["id"], d["roles"], d["donor_id"], d["consumer_id"]]))
            .collect()
    };
    assert_eq!(devices(&after), devices(&state));
    assert_eq!(
        after["consumers"][0]["budget"],
        state["consumers"][0]["budget"]
    );
    assert_eq!(
        after["donors"][0]["paused_by"],
        state["donors"][0]["paused_by"]
    );
    assert_eq!(after["gateway"]["policy"], state["gateway"]["policy"]);

    // On its socket, a message the app does not send closes it, and changes nothing.
    ws.sock
        .send(Message::Text(r#"{"type":"pool_view","on":true}"#.into()))
        .await
        .unwrap();
    let closed = ws
        .expect("close", 5 * SECOND, |m| matches!(m, Msg::Closed(_)))
        .await;
    assert!(matches!(closed, Msg::Closed(Some(4400))), "{closed:?}");
    assert_eq!(gw.state()["v2"]["pool_view"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_status_and_an_extra_account_share_the_original_device_socket() {
    let gw = Gateway::start("accounts", &[]);
    let d = gw.member(
        "Ada",
        "Desk",
        json!({
            "uses": true, "shares": {"codex": {"5h": 90, "week": 10}}
        }),
    );
    let (_, mut donor) = hello(gw.port, &d.id, &d.key, "0.1.2", 0).await.welcomed();
    // Old apps omit accounts and pool and keep their original donor ID.
    let legacy = Control::Status {
        logins: vec![Provider::Codex],
        slots: 2,
        owner: Value::Null,
        version: "0.1.2".into(),
        share: true,
        renew_failed: Vec::new(),
        pool: false,
        accounts: Vec::new(),
    };
    assert!(!legacy.encode().contains("accounts"));
    assert!(!legacy.encode().contains("pool"));
    donor.send(&legacy).await;
    let Msg::Text(Control::DonorView { view, accounts }) = donor
        .expect("legacy view", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::DonorView { .. }))
        })
        .await
    else {
        unreachable!()
    };
    let base = d.donor_id();
    assert_eq!(view["id"], base);
    assert_eq!(view["state"], "ready");
    assert!(accounts.is_empty());

    let key = "0123456789abcdef0123456789abcdef".to_owned();
    let email = "login@fixture";
    let read_at = relay_gateway::now();
    let usage = |week| {
        Some(CodexUsageReport {
            reading: Some(provider::CodexUsageReading {
                read_at,
                quota: provider::Quota {
                    secondary_pct: Some(week),
                    secondary_reset_at: Some(read_at + 86400.0),
                    ..provider::Quota::default()
                },
                limit_reached: false,
            }),
        })
    };
    let status = |owner| Control::Status {
        logins: vec![Provider::Codex],
        slots: 2,
        owner: Value::Null,
        version: VERSION.into(),
        share: true,
        renew_failed: Vec::new(),
        pool: false,
        accounts: vec![
            AccountStatus {
                antigravity_usage: None,
                codex_usage: usage(16.0),
                key: Some(key.clone()),
                provider: Provider::Codex,
                available: true,
                owner,
                renew_failed: false,
                folder: "private-work-folder".into(),
                email: Some(email.into()),
            },
            AccountStatus {
                antigravity_usage: None,
                codex_usage: usage(28.0),
                key: None,
                provider: Provider::Codex,
                available: true,
                owner: Value::Null,
                renew_failed: false,
                folder: ".codex".into(),
                email: None,
            },
        ],
    };
    let extra = format!("{base}~codex~{key}");
    let shares = |v: &Value| {
        let win = &v["providers"]["codex"]["donation"];
        (win["5h"]["share"].as_f64(), win["week"]["share"].as_f64())
    };
    for (owner, expected) in [
        (Value::Null, (70.0, 10.0)),
        (
            json!({"shares": {"codex": {"5h": 85, "week": 12}}}),
            (85.0, 10.0),
        ),
    ] {
        donor.send(&status(owner)).await;
        let Msg::Text(Control::DonorView { view, accounts }) = donor
            .expect("account view", 5 * SECOND, |m| {
                matches!(m, Msg::Text(Control::DonorView { .. }))
            })
            .await
        else {
            unreachable!()
        };
        assert_eq!(shares(&view), (Some(70.0), Some(10.0)));
        assert_eq!(
            shares(&accounts[&key]),
            (Some(expected.0), Some(expected.1))
        );
        assert_eq!(accounts[&key]["id"], extra);
        let weekly = |v: &Value| v["providers"]["codex"]["donation"]["week"].clone();
        assert_eq!(weekly(&view)["reported_pct"], 28.0);
        assert_eq!(weekly(&accounts[&key])["reported_pct"], 16.0);
        assert_eq!(weekly(&view)["reading_source"], "endpoint");
    }

    let (code, _) = gw.json("POST", "/api/pool-view", json!({"on": true}));
    assert_eq!(code, 200);
    let reader_status = Control::Status {
        logins: Vec::new(),
        slots: 1,
        owner: Value::Null,
        version: VERSION.into(),
        share: false,
        renew_failed: Vec::new(),
        accounts: Vec::new(),
        pool: true,
    };
    let mut own_client = connect(&gw, &d).await;
    own_client.send(&reader_status).await;
    let (_, own) = next_pool(&mut own_client).await;
    let own = own.unwrap();
    let codex = own.agents.iter().find(|a| a.agent == "codex").unwrap();
    assert_eq!(codex.donors.len(), 2);
    assert!(codex.donors.iter().all(|d| d.mine));
    assert_eq!(codex.pool.five_hour.share, 0.0);
    assert_eq!(codex.pool.week.left, 0.0);

    let laptop = gw.member("Ada", "Laptop", json!({"uses": true}));
    let mut ada_reader = connect(&gw, &laptop).await;
    ada_reader.send(&reader_status).await;
    let (_, view) = next_pool(&mut ada_reader).await;
    let view = view.unwrap();
    let codex = view.agents.iter().find(|a| a.agent == "codex").unwrap();
    assert_eq!(codex.donors.len(), 2);
    assert!(codex.donors.iter().all(|d| d.mine && d.device == "Desk"));
    assert_eq!(codex.pool.five_hour.left, 0.0);
    assert_eq!(codex.pool.week.left, 0.0);

    let bo = gw.member("Bo", "Laptop", json!({"uses": true}));
    let mut reader = connect(&gw, &bo).await;
    reader.send(&reader_status).await;
    let (text, view) = next_pool(&mut reader).await;
    let view = view.unwrap();
    let codex = view.agents.iter().find(|a| a.agent == "codex").unwrap();
    assert_eq!(codex.donors.len(), 2);
    assert_eq!(codex.pool.five_hour.left, 155.0);
    assert_eq!(codex.pool.week.left, 20.0);
    assert!(codex
        .donors
        .iter()
        .all(|d| !d.mine && d.name == "Ada" && d.device == "Desk"));
    let rows = view.board["donors"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .all(|d| d["name"] == "Desk" && d["person"] == "Ada"));
    assert_ne!(rows[0]["id"], rows[1]["id"]);
    assert_eq!(rows[1]["account_of"], rows[0]["id"]);
    assert!(gw.state().to_string().contains(email));
    for private in [email, "private-work-folder", &extra, &base] {
        assert!(!text.contains(private), "{private} in {text}");
    }

    let id = own_client
        .req(&codex_body("own device may not use either account"))
        .await;
    assert_eq!(own_client.response(id, 5 * SECOND).await.0, 429);

    // Switching back to an old app withdraws the extra login without losing its record.
    let old = sharing(&gw, &d, 2).await;
    old.close().await;
    assert_eq!(gw.donor_state(&extra)["state"], "offline");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn withdrawing_an_extra_login_makes_room_for_its_replacement() {
    use protocol::messages::{AccountStatus, MAX_ACCOUNTS};

    let gw = Gateway::start("replace-login", &[]);
    let desk = gw.donor("Desk");
    let mut ws = connect(&gw, &desk).await;
    let laptop = gw.consumer("Laptop");
    let mut user = connect(&gw, &laptop).await;
    for first in [0, 1, 0] {
        let selected = if first == 0 { 0 } else { MAX_ACCOUNTS };
        ws.send(&Control::Status {
            logins: Vec::new(),
            slots: 2,
            owner: Value::Null,
            version: VERSION.into(),
            share: true,
            renew_failed: Vec::new(),
            pool: false,
            accounts: (first..first + MAX_ACCOUNTS)
                .map(|i| AccountStatus {
                    antigravity_usage: None,
                    codex_usage: None,
                    key: Some(format!("{i:032x}")),
                    provider: Provider::Codex,
                    available: i == selected,
                    owner: Value::Null,
                    renew_failed: false,
                    folder: format!("codex-{i}"),
                    email: None,
                })
                .collect(),
        })
        .await;
        let Msg::Text(Control::DonorView { accounts, .. }) = ws
            .expect("donor view", 5 * SECOND, |m| {
                matches!(m, Msg::Text(Control::DonorView { .. }))
            })
            .await
        else {
            unreachable!()
        };
        assert_eq!(accounts.len(), MAX_ACCOUNTS);
        assert!((first..first + MAX_ACCOUNTS).all(|i| accounts.contains_key(&format!("{i:032x}"))));
        let request = user.req(&codex_body("use the selected account")).await;
        let Msg::Text(Control::Job { id, account, .. }) = ws
            .expect("job", 5 * SECOND, |m| {
                matches!(m, Msg::Text(Control::Job { .. }))
            })
            .await
        else {
            unreachable!()
        };
        assert_eq!(account, Some(format!("{selected:032x}")));
        ws.expect(
            "job body",
            5 * SECOND,
            |m| matches!(m, Msg::Bin(wire, _) if *wire == id),
        )
        .await;
        ws.answer(id, COMPLETED).await;
        assert_eq!(user.response(request, 5 * SECOND).await.0, 200);
    }
    let retired = format!("{}~codex~{MAX_ACCOUNTS:032x}", desk.donor_id());
    assert_eq!(gw.donor_state(&retired)["state"], "offline");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicate_account_keeps_earliest_donor_and_hands_over() {
    use protocol::messages::AccountStatus;

    let gw = Gateway::start("dup-account", &[]);
    assert_eq!(
        gw.json("POST", "/api/pool-view", json!({"on": true})).0,
        200
    );
    let shares = json!({"shares": {"codex": {"5h": 50, "week": 50}}});
    let first = gw.member("Alice", "First", shares.clone());
    let second = gw.member("Bob", "Second", shares);
    let consumer = gw.consumer("Carol");

    let make_status = |email: &str, paused: bool| Control::Status {
        logins: vec![Provider::Codex],
        slots: 2,
        owner: if paused {
            json!({"paused": ["codex"]})
        } else {
            Value::Null
        },
        version: VERSION.into(),
        share: true,
        renew_failed: Vec::new(),
        pool: false,
        accounts: vec![AccountStatus {
            key: None,
            provider: Provider::Codex,
            available: true,
            owner: Value::Null,
            renew_failed: false,
            folder: ".codex".into(),
            email: Some(email.into()),
            codex_usage: None,
            antigravity_usage: None,
        }],
    };

    let mut ws1 = connect(&gw, &first).await;
    ws1.send(&make_status("Shared@Example.Test", false)).await;
    let Msg::Text(Control::DonorView { view: v1, .. }) = ws1
        .expect("first view", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::DonorView { .. }))
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(v1["providers"]["codex"]["state"], "ok");

    // Second device connects later with the same email (different case) and is turned off.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let mut ws2 = connect(&gw, &second).await;
    ws2.send(&make_status("shared@example.test", false)).await;
    let Msg::Text(Control::DonorView { view: v2, .. }) = ws2
        .expect("second duplicate view", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::DonorView { .. }))
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(v2["providers"]["codex"]["state"], "duplicate");

    // Pool view omits the shadowed duplicate donor and never exposes the email.
    let mut user = connect(&gw, &consumer).await;
    user.send(&Control::Status {
        logins: Vec::new(),
        slots: 1,
        owner: Value::Null,
        version: VERSION.into(),
        share: false,
        renew_failed: Vec::new(),
        accounts: Vec::new(),
        pool: true,
    })
    .await;
    let (pool_text, pool) = next_pool(&mut user).await;
    let pool = pool.unwrap();
    let codex = pool.agents.iter().find(|a| a.agent == "codex").unwrap();
    assert_eq!(codex.donors.len(), 1);
    assert_eq!(codex.donors[0].name, "Alice");
    assert!(!pool_text
        .to_ascii_lowercase()
        .contains("shared@example.test"));

    // Requests route to the earliest donor (ws1), not ws2.
    let req1 = user.req(&codex_body("routed to first")).await;
    let Msg::Text(Control::Job { id: j1, .. }) = ws1
        .expect("job on first", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::Job { .. }))
        })
        .await
    else {
        unreachable!()
    };
    ws1.expect(
        "job1 body",
        5 * SECOND,
        |m| matches!(m, Msg::Bin(w, _) if *w == j1),
    )
    .await;
    ws1.answer(j1, COMPLETED).await;
    assert_eq!(user.response(req1, 5 * SECOND).await.0, 200);

    // When the earliest donor pauses, the later donor automatically takes over and gets a view push.
    ws1.send(&make_status("Shared@Example.Test", true)).await;
    let Msg::Text(Control::DonorView { view: v2_promoted, .. }) = ws2
        .expect("second promoted view", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::DonorView { view, .. }) if view["providers"]["codex"]["state"] == "ok")
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(v2_promoted["providers"]["codex"]["state"], "ok");

    let req2 = user.req(&codex_body("routed to second")).await;
    let Msg::Text(Control::Job { id: j2, .. }) = ws2
        .expect("job on second", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::Job { .. }))
        })
        .await
    else {
        unreachable!()
    };
    ws2.expect(
        "job2 body",
        5 * SECOND,
        |m| matches!(m, Msg::Bin(w, _) if *w == j2),
    )
    .await;
    ws2.answer(j2, COMPLETED).await;
    assert_eq!(user.response(req2, 5 * SECOND).await.0, 200);

    // If First resumes while Second is already donating, First started later so First is duplicate.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    ws1.send(&make_status("Shared@Example.Test", false)).await;
    let Msg::Text(Control::DonorView { view: v1_dup, .. }) = ws1
        .expect("first now duplicate", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::DonorView { view, .. }) if view["providers"]["codex"]["state"] == "duplicate")
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(v1_dup["providers"]["codex"]["state"], "duplicate");

    // When Second disconnects, First immediately takes over again.
    ws2.close().await;
    let Msg::Text(Control::DonorView { view: v1_back, .. }) = ws1
        .expect("first takes over on disconnect", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::DonorView { view, .. }) if view["providers"]["codex"]["state"] == "ok")
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(v1_back["providers"]["codex"]["state"], "ok");

    ws1.close().await;
    user.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unhealthy_antigravity_donor_does_not_shadow_healthy_donor() {
    use protocol::messages::AccountStatus;
    use provider::antigravity::AntigravityShareReading;
    use provider::Quota;

    let gw = Gateway::start("dup-ag-health", &[]);
    assert_eq!(
        gw.json("POST", "/api/pool-view", json!({"on": true})).0,
        200
    );
    let shares = json!({"shares": {"antigravity": {"5h": 50, "week": 50}}});
    let old_donor = gw.member("Old", "OldDevice", shares.clone());
    let new_donor = gw.member("New", "NewDevice", shares);
    let consumer = gw.consumer("Carol");

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let fresh_usage = || {
        Some(AntigravityShareReading {
            read_at: now,
            gemini: Some(Quota {
                primary_pct: Some(20.0),
                primary_reset_at: Some(now + 3600.0),
                secondary_pct: Some(30.0),
                secondary_reset_at: Some(now + 86400.0),
            }),
        })
    };

    let make_status = |has_login: bool, usage: Option<AntigravityShareReading>| Control::Status {
        logins: if has_login {
            vec![Provider::Antigravity]
        } else {
            Vec::new()
        },
        slots: 2,
        owner: Value::Null,
        version: VERSION.into(),
        share: true,
        renew_failed: Vec::new(),
        pool: false,
        accounts: vec![AccountStatus {
            key: None,
            provider: Provider::Antigravity,
            available: has_login,
            owner: Value::Null,
            renew_failed: false,
            folder: "antigravity-cli".into(),
            email: Some("shared@example.test".into()),
            codex_usage: None,
            antigravity_usage: usage,
        }],
    };

    // Older donor connects first with NO Antigravity quota reading (stuck in `unreachable`).
    let mut ws_old = connect(&gw, &old_donor).await;
    ws_old.send(&make_status(true, None)).await;
    let Msg::Text(Control::DonorView { view: v_old, .. }) = ws_old
        .expect("old unreachable view", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::DonorView { .. }))
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(v_old["providers"]["antigravity"]["state"], "unreachable");

    // Newer donor connects later, initially before its first quota poll completes:
    // the unhealthy older donor MUST NOT shadow it as `duplicate`, so it can complete its poll.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let mut ws_new = connect(&gw, &new_donor).await;
    ws_new.send(&make_status(true, None)).await;
    let Msg::Text(Control::DonorView {
        view: v_new_init, ..
    }) = ws_new
        .expect("new initial view", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::DonorView { .. }))
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(
        v_new_init["providers"]["antigravity"]["state"],
        "unreachable"
    );

    // Newer donor finishes its quota poll -> immediately becomes `ok` and shadows the older donor.
    ws_new.send(&make_status(true, fresh_usage())).await;
    let Msg::Text(Control::DonorView { view: v_new_ok, .. }) = ws_new
        .expect("new healthy view", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::DonorView { view, .. }) if view["providers"]["antigravity"]["state"] == "ok")
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(v_new_ok["providers"]["antigravity"]["state"], "ok");

    let Msg::Text(Control::DonorView { view: v_old_dup, .. }) = ws_old
        .expect("old shadowed by healthy new", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::DonorView { view, .. }) if view["providers"]["antigravity"]["state"] == "duplicate")
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(v_old_dup["providers"]["antigravity"]["state"], "duplicate");

    // Pool view lists only the healthy newer donor, not the unreachable older one.
    let mut user = connect(&gw, &consumer).await;
    user.send(&Control::Status {
        logins: Vec::new(),
        slots: 1,
        owner: Value::Null,
        version: VERSION.into(),
        share: false,
        renew_failed: Vec::new(),
        accounts: Vec::new(),
        pool: true,
    })
    .await;
    let (_, pool) = next_pool(&mut user).await;
    let pool = pool.unwrap();
    let ag = pool
        .agents
        .iter()
        .find(|a| a.agent == "antigravity")
        .unwrap();
    assert_eq!(ag.donors.len(), 1);
    assert_eq!(ag.donors[0].name, "New");
    assert_eq!(ag.donors[0].state, "ready");

    // Simulate hourly renewal dip: newer donor drops login briefly, then returns with cached quota.
    // The unreachable older donor still must NOT steal the slot permanently.
    ws_new.send(&make_status(false, None)).await;
    let _ = ws_new
        .expect("new no_login view", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::DonorView { view, .. }) if view["providers"]["antigravity"]["state"] == "no_login")
        })
        .await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    ws_new.send(&make_status(true, None)).await;
    let Msg::Text(Control::DonorView { view: v_new_back, .. }) = ws_new
        .expect("new regains ok after renewal", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::DonorView { view, .. }) if view["providers"]["antigravity"]["state"] == "ok")
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(v_new_back["providers"]["antigravity"]["state"], "ok");

    ws_old.close().await;
    ws_new.close().await;
    user.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slack_update_notifies_outdated_devices_and_respects_cooldown() {
    use protocol::messages::NoticeKind;

    let (slack, slack_port) = StandInSlack::start();
    let hook = format!("http://127.0.0.1:{slack_port}/services/T0/B0/updtest");
    let gw = Gateway::start("slack-update", &[("RELAY_SLACK_WEBHOOK", &hook)]);

    let old_dev = gw.member("Om", "Om MacBook", json!({"uses": true}));
    let cur_dev = gw.member("Deb", "Deb MacBook", json!({"uses": true}));
    assert_eq!(
        gw.json(
            "POST",
            "/api/slack/user",
            json!({"person": "Om", "user": "U0OM123"})
        )
        .0,
        200
    );
    assert_eq!(
        gw.json(
            "POST",
            "/api/slack/user",
            json!({"person": "Deb", "user": "U0DEB456"})
        )
        .0,
        200
    );

    let (_, mut ws_old) = hello(gw.port, &old_dev.id, &old_dev.key, "0.1.7", 0)
        .await
        .welcomed();
    let (_, ws_cur) = hello(gw.port, &cur_dev.id, &cur_dev.key, "0.1.9", 0)
        .await
        .welcomed();

    // Target 0.1.9 -> mentions Om (`0.1.7`), skips Deb (`0.1.9`), sends in-app notice to Om.
    let (status, got) = gw.json("POST", "/api/slack/update", json!({"version": "0.1.9"}));
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["outcome"], "sent");
    assert_eq!(got["devices"], 1);
    assert_eq!(got["mentions"], 1);
    assert_eq!(got["notices"], 1);

    slack.wait_post("Agent Relay *0.1.9* is out");
    let posted = slack.posts().pop().unwrap();
    assert!(posted.contains("<@U0OM123>"), "{posted}");
    assert!(posted.contains("`0.1.7`"), "{posted}");
    assert!(!posted.contains("U0DEB456"), "{posted}");

    ws_old
        .expect("update notice to outdated device", 5 * SECOND, |m| {
            matches!(
                m,
                Msg::Text(Control::Notice {
                    kind: NoticeKind::UpdateAvailable,
                    text,
                }) if text.contains("0.1.9")
            )
        })
        .await;

    // Immediate second click hits the 60-second admin guard.
    let (status, got) = gw.json("POST", "/api/slack/update", json!({"version": "0.1.9"}));
    assert_eq!(status, 429, "{got}");
    assert_eq!(got["outcome"], "cooldown");

    // When target is <= every connected device, returns `up_to_date` without posting.
    let (status, got) = gw.json("POST", "/api/slack/update", json!({"version": "0.1.7"}));
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["outcome"], "up_to_date");
    assert_eq!(got["devices"], 0);

    ws_old.close().await;
    ws_cur.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slack_release_watcher_announces_new_release_with_notes_once() {
    use protocol::messages::NoticeKind;

    let (slack, slack_port) = StandInSlack::start();
    let hook = format!("http://127.0.0.1:{slack_port}/services/T0/B0/relwatch");
    let gw = Gateway::start(
        "slack-release-watch",
        &[
            ("RELAY_SLACK_WEBHOOK", &hook),
            ("RELAY_SLACK_RELEASE_POLL", "0.1"),
            ("RELAY_SLACK_RELEASE_SETTLE", "0.2"),
            ("RELAY_SLACK_RELEASE_STALE", "600"),
        ],
    );
    let old_dev = gw.member("Om", "MacBook", json!({"uses": true}));
    assert_eq!(
        gw.json(
            "POST",
            "/api/slack/user",
            json!({"person": "Om", "user": "U0OM123"})
        )
        .0,
        200
    );
    let (_, mut ws_old) = hello(gw.port, &old_dev.id, &old_dev.key, "0.1.9", 0)
        .await
        .welcomed();

    let rel_dir = gw.data.join("releases");
    std::fs::create_dir_all(&rel_dir).unwrap();
    std::fs::write(rel_dir.join("agent-relay_0.1.10_universal.dmg"), b"dmg").unwrap();
    std::fs::write(
        rel_dir.join("latest.json"),
        serde_json::to_string(&json!({
            "version": "0.1.10",
            "notes": "- Fixed Gemini 4 Neon efforts\n- Added `relay agy` alias",
            "pub_date": "2026-12-04T10:00:00Z",
            "platforms": {},
            "downloads": [{
                "os": "macos",
                "arch": "universal",
                "kind": "dmg",
                "file": "agent-relay_0.1.10_universal.dmg",
                "size": 3,
                "sha256": "abc"
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    slack.wait_post("Agent Relay *0.1.10* is out");
    let posts = slack.posts();
    assert_eq!(posts.len(), 1, "{posts:?}");
    let posted = &posts[0];
    assert!(posted.contains("*What's new:*"), "{posted}");
    assert!(posted.contains("• Fixed Gemini 4 Neon efforts"), "{posted}");
    assert!(posted.contains("• Added `relay agy` alias"), "{posted}");
    assert!(posted.contains("<@U0OM123>"), "{posted}");

    ws_old
        .expect("auto release notice", 5 * SECOND, |m| {
            matches!(
                m,
                Msg::Text(Control::Notice {
                    kind: NoticeKind::UpdateAvailable,
                    text,
                }) if text.contains("0.1.10")
            )
        })
        .await;

    // Subsequent watcher ticks must not double-post.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(slack.posts().len(), 1);
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(gw.data.join("state.json")).unwrap())
            .unwrap();
    assert_eq!(state["slack"]["announced_release"], "0.1.10");

    ws_old.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_pause_stops_new_requests_persists_and_resumes() {
    let gw = Gateway::start("relay-pause", &[]);
    let donor = gw.donor("Bo");
    let consumer = gw.consumer("Ann");

    let mut dws = connect(&gw, &donor).await;
    dws.set_share(vec![Provider::Codex], 2).await;
    let _ = dws
        .expect("donor view", 5 * SECOND, |m| {
            matches!(m, Msg::Text(Control::DonorView { .. }))
        })
        .await;
    let mut cws = connect(&gw, &consumer).await;

    // Running by default: request routes to donor and succeeds.
    let body = codex_body("hi");
    let r1 = cws.req(&body).await;
    let (j1, _) = dws.job(5 * SECOND).await;
    dws.answer(j1, COMPLETED).await;
    let (s1, d1, _) = cws.response(r1, 5 * SECOND).await;
    assert_eq!((s1, d1.as_slice()), (200, COMPLETED));

    // Bad payload rejected.
    let (status, _) = gw.json("POST", "/api/relay/pause", json!({"paused": "yes"}));
    assert_eq!(status, 400);

    // Admin pauses the whole relay: persisted in state.json and visible in /api/state.
    let (status, got) = gw.json("POST", "/api/relay/pause", json!({"paused": true}));
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["paused"], true);
    let snap = gw.state();
    assert_eq!(snap["v2"]["paused"], true);
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(gw.data.join("state.json")).unwrap())
            .unwrap();
    assert_eq!(saved["relay_paused"], true);

    // New consumer request is immediately refused with 503 without touching the donor.
    let r2 = cws.req(&body).await;
    let (s2, d2, _) = cws.response(r2, 5 * SECOND).await;
    assert_eq!(s2, 503);
    assert!(
        String::from_utf8_lossy(&d2).contains("paused by the admin"),
        "{}",
        String::from_utf8_lossy(&d2)
    );
    // Only a late flow-control ack for the first answer may still reach the donor.
    while let Some(m) = dws.next(Duration::from_millis(200)).await {
        assert!(
            matches!(m, Msg::Text(Control::Ack { id, .. }) if id == j1),
            "{m:?}"
        );
    }

    // Admin resumes the relay: new requests route cleanly again.
    let (status, got) = gw.json("POST", "/api/relay/pause", json!({"paused": false}));
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["paused"], false);
    let r3 = cws.req(&body).await;
    let (j3, _) = dws.job(5 * SECOND).await;
    dws.answer(j3, COMPLETED).await;
    let (s3, d3, _) = cws.response(r3, 5 * SECOND).await;
    assert_eq!((s3, d3.as_slice()), (200, COMPLETED));

    cws.close().await;
    dws.close().await;
}

// Only test builds expose a literal-loopback provider transport.
#[cfg(debug_assertions)]
mod hosted {
    use super::*;
    use protocol::messages::{HostedOffer, HostedToken};
    const KEY: &str = "hown_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const GOOD: &str = "sk-standin-hosted-access-123456789";
    /// A Codex terminal event: a stream without one is reported as truncated.
    const LAST: &[u8] = b"data: {\"type\":\"response.completed\",\"response\":{}}\n\n";
    fn grant() -> String {
        policy::request::digest(KEY)
    }
    fn owner(gw: &Gateway, body: Value) -> (u16, Value) {
        let (status, _, bytes) = gw.call(
            "POST",
            "/v2/hosted/owner",
            Some(body.to_string().as_bytes()),
            &[
                ("content-type", "application/json".into()),
                ("authorization", format!("Bearer {KEY}")),
            ],
        );
        (status, serde_json::from_slice(&bytes).unwrap())
    }
    fn gateway(seconds: &str) -> Gateway {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        tokio::spawn(async move {
            use axum::{
                body::{Body, Bytes},
                http::HeaderMap,
                response::Response,
            };
            let app=axum::Router::new().fallback(|uri:axum::http::Uri,headers:HeaderMap|async move{
                let auth=headers["authorization"].to_str().unwrap();
                if uri.path()=="/wham/usage"{
                    let body=json!({"rate_limit":{"limit_reached":false,
                        "primary_window":{"used_percent":5,"limit_window_seconds":18000,"reset_at":now()+18000},
                        "secondary_window":{"used_percent":5,"limit_window_seconds":604800,"reset_at":now()+604800}}});
                    return Response::new(Body::from(body.to_string()))
                }
                assert_eq!(uri.path(),"/responses");
                if auth=="Bearer reject-this-credential" {
                    return Response::builder().status(401).body(Body::from("secret-error-canary")).unwrap()
                }
                assert_eq!(auth,format!("Bearer {GOOD}"));
                let stream=futures_util::stream::iter([b"data: first\n\n".as_slice(),LAST]).then(|b|async move {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    Ok::<_,std::io::Error>(Bytes::from_static(b))
                });
                Response::builder().header("content-type","text/event-stream").body(Body::from_stream(stream)).unwrap()
            });
            axum::serve(listener, app).await.unwrap();
        });
        Gateway::start(
            "hosted",
            &[
                ("RELAY_HOSTED_ACCESS_TOKENS", "1"),
                ("RELAY_HOSTED_PROVIDERS", "codex"),
                ("RELAY_HOSTED_MAX_OFFLINE_SECONDS", seconds),
                ("RELAY_HOSTED_TEST_UPSTREAM", &url),
                ("RELAY_QUEUE_SECONDS", "1"),
            ],
        )
    }
    async fn status(ws: &mut Ws) {
        ws.send(&Control::Status {
            logins: vec![Provider::Claude],
            share: true,
            slots: 2,
            version: VERSION.into(),
            pool: true,
            owner: Value::Null,
            renew_failed: vec![],
            accounts: vec![AccountStatus {
                key: None,
                provider: Provider::Codex,
                available: false,
                owner: Value::Null,
                folder: "standin".into(),
                email: Some("test@fixture.invalid".into()),
                renew_failed: false,
                codex_usage: None,
                antigravity_usage: None,
            }],
        })
        .await;
    }
    async fn offer(ws: &mut Ws, generation: &str) {
        ws.send(&Control::HostedOffer(HostedOffer {
            provider: Provider::Codex,
            account: None,
            grant: grant(),
            generation: generation.into(),
            max_offline_seconds: 43200,
            stop_at: 90.,
        }))
        .await;
    }
    async fn upload(gw: &Gateway, ws: &mut Ws, generation: &str, token: &str) {
        offer(ws, generation).await;
        let Msg::Text(Control::HostedChallenge { challenge, .. }) = ws
            .expect("challenge", 3 * SECOND, |m| {
                matches!(m, Msg::Text(Control::HostedChallenge { .. }))
            })
            .await
        else {
            unreachable!()
        };
        ws.send(&Control::HostedToken(HostedToken {
            challenge,
            access_token: token.into(),
            expires_at: now() + 3600,
            chatgpt_account_id: None,
        }))
        .await;
        let until = Instant::now() + 3 * SECOND;
        loop {
            let s = owner(gw, json!({"action":"state"})).1;
            if s["state"] == "active" {
                break;
            }
            assert!(Instant::now() < until, "{s}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    #[tokio::test]
    async fn off_by_default() {
        let gw = Gateway::start("no-hosting", &[]);
        let d = gw.donor("Ada");
        let (welcome, mut ws) = hello(gw.port, &d.id, &d.key, VERSION, 0).await.welcomed();
        assert!(!welcome.encode().contains("hosted_access"));
        status(&mut ws).await;
        offer(&mut ws, &protocol::token_hex(16)).await;
        ws.expect("refused", 3 * SECOND, |m| {
            matches!(m, Msg::Closed(Some(close::PROTOCOL)))
        })
        .await;
    }
    #[tokio::test]
    async fn sleeping_mixed_donor_streams_and_remote_revision_survives_reconnect() {
        let gw = gateway("120");
        let d = gw.member(
            "Ada",
            "Laptop",
            json!({"shares":{"codex":{"5h":90,"week":90},"claude":{"5h":90,"week":90}}}),
        );
        let mut app = connect(&gw, &d).await;
        status(&mut app).await;
        let generation = protocol::token_hex(16);
        upload(&gw, &mut app, &generation, GOOD).await;
        let mut consumer = connect(&gw, &gw.consumer("Bob")).await;
        let id = consumer.req(&codex_body("no spoof")).await;
        app.answer(id, b"fake").await;
        let (_, body, end) = consumer.response(id, 5 * SECOND).await;
        assert_eq!(end, End::Done);
        assert_eq!(body, [b"data: first\n\n".as_slice(), LAST].concat());
        app.close().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let snapshot = gw.donor_state(&d.donor_id());
        assert_eq!(snapshot["providers"]["claude"]["state"], "no_login");
        assert_eq!(snapshot["providers"]["codex"]["hosted"], true);
        assert_eq!(
            owner(&gw, json!({"action":"state"})).1["state"],
            "active_offline"
        );
        let id = consumer.req(&codex_body("while asleep")).await;
        consumer
            .expect(
                "first chunk",
                3 * SECOND,
                |m| matches!(m,Msg::Bin(i,b) if *i==id && b==b"data: first\n\n"),
            )
            .await;
        assert_eq!(consumer.response(id, 3 * SECOND).await.1, LAST);
        let update = |revision: u64, paused: bool, week: u32| {
            owner(
                &gw,
                json!({"action":"update","revision":revision,"owner":{"five_hour":23,"week":week,"paused":paused}}),
            )
        };
        assert_eq!(update(1, true, 10).0, 200);
        let mut app = connect(&gw, &d).await;
        status(&mut app).await;
        offer(&mut app, &generation).await;
        app.expect("still paused",3*SECOND,|m|matches!(m,Msg::Text(Control::HostedState(s)) if s.state=="paused" && s.revision==2)).await;
        assert_eq!(update(1, false, 50).0, 409);
        assert_eq!(
            gw.donor_state(&d.donor_id())["providers"]["codex"]["state"],
            "paused"
        );
        assert_eq!(update(2, false, 0).0, 200);
        assert_eq!(
            gw.donor_state(&d.donor_id())["providers"]["codex"]["state"],
            "exhausted"
        );
        assert_eq!(update(3, false, 10).0, 200);
        app.close().await;
        let id = consumer.req(&codex_body("wipe me")).await;
        consumer
            .expect("live", 3 * SECOND, |m| matches!(m,Msg::Bin(i,_) if *i==id))
            .await;
        assert_eq!(owner(&gw, json!({"action":"revoke"})).1["state"], "revoked");
        assert!(matches!(
            consumer.response(id, 3 * SECOND).await.2,
            End::Abort(_)
        ));
        let mut app = connect(&gw, &d).await;
        status(&mut app).await;
        offer(&mut app, &generation).await;
        app.expect(
            "revoked",
            3 * SECOND,
            |m| matches!(m,Msg::Text(Control::HostedState(s)) if s.state=="revoked"),
        )
        .await;
        let log = gw.log();
        assert!(
            log.contains("\"rid\""),
            "the gateway logged the hosted requests"
        );
        for text in [
            gw.state().to_string(),
            std::fs::read_to_string(gw.data.join("state.json")).unwrap(),
            log,
        ] {
            for secret in [GOOD, KEY, "secret-error-canary", "while asleep"] {
                assert!(!text.contains(secret), "{secret} leaked");
            }
        }
    }
    #[tokio::test]
    async fn rejection_requests_refresh_and_offline_expiry_requires_new_upload() {
        let gw = gateway("2");
        let d = gw.donor("Ada");
        let mut app = connect(&gw, &d).await;
        status(&mut app).await;
        upload(
            &gw,
            &mut app,
            &protocol::token_hex(16),
            "reject-this-credential",
        )
        .await;
        let mut user = connect(&gw, &gw.consumer("Bob")).await;
        let id = user.req(&codex_body("reject")).await;
        app.expect("refresh", 4 * SECOND, |m| {
            matches!(m, Msg::Text(Control::HostedRefresh { rejected: true, .. }))
        })
        .await;
        assert!(
            !String::from_utf8_lossy(&user.response(id, 5 * SECOND).await.1)
                .contains("secret-error-canary")
        );
        let generation = protocol::token_hex(16);
        upload(&gw, &mut app, &generation, GOOD).await;
        app.close().await;
        let id = user.req(&codex_body("resumed")).await;
        assert_eq!(user.response(id, 3 * SECOND).await.0, 200);
        tokio::time::sleep(3 * SECOND).await;
        assert_eq!(
            owner(&gw, json!({"action":"state"})).1["state"],
            "token_expired"
        );
        let mut app = connect(&gw, &d).await;
        status(&mut app).await;
        offer(&mut app, &generation).await;
        app.expect("renew", 3 * SECOND, |m| {
            matches!(
                m,
                Msg::Text(Control::HostedRefresh {
                    rejected: false,
                    ..
                })
            )
        })
        .await;
    }
}
