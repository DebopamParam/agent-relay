//! End to end: the real Codex and Claude Code CLIs -> `relay` -> `relay-gateway` -> `relay
//! share` -> stand-in providers. Every role runs as its own process on loopback with
//! throwaway homes; the checks are the behaviour the product depends on. The Python checks
//! this replaces, and those dropped with v1, are listed in docs/design/m8-test-port.md.
//!
//!     cargo test -p relay-tests --test e2e -- --nocapture
//!
//! It builds the release `relay-gateway` and `relay` first, unless `RELAY_GATEWAY_BIN` and
//! `RELAY_BIN` name binaries to test. The `codex` and `claude` CLIs must be on the `PATH`
//! (`npm install -g @openai/codex @anthropic-ai/claude-code`); without them their checks
//! fail. `RELAY_KEEP_TMP=1` keeps the throwaway folder (logs included).
//!
//! Linux and macOS: the run uses Unix file modes and signals. On Windows the app is checked by
//! `app/smoke-windows.py` instead.
#![cfg(unix)]

use base64::Engine as _;
use relay_tests::http::{call, call_watch, open_stream, Body, Resp};
use relay_tests::standin::{self, Upstream};
use relay_tests::{
    binaries, clean_env, command, now, read, read_json, run, wait_for, which, with, write, Checks,
    Output, Procs, Scratch,
};
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

// Below the ports the system hands out by itself (32768 and up on Linux, 16000 and up in
// gVisor), so a client connection made during the test cannot take one first.
const GW: u16 = 14787;
const UP: u16 = 14900;
/// The owner page of the pool's Good donor.
const PANEL: u16 = GW + 50;
/// The `relay serve` the direct checks go through.
const DIRECT: u16 = GW + 41;
const SERVE: u16 = GW + 40;
const POOL: u16 = GW + 1;
const POOL_DEVICE: u16 = GW + 44;
const RIYA_LAPTOP: u16 = GW + 43;
const ADMIN: &str = "test-admin-token-0123456789";
const DONOR_ACCESS: &str = "donor-access-token-abcdefghijklmnop";
const DONOR_CLAUDE: &str = "sk-ant-oat-donor-claude-login-0123456789";
/// The fixture's Codex and Claude Code display identities.
const DONOR_EMAILS: [&str; 2] = ["donor.codex@example.com", "donor.claude@example.com"];
const CODEX_CLIENT: [(&str, &str); 2] = [
    ("originator", "codex_exec"),
    ("User-Agent", "codex_exec/0.164.0 (test)"),
];
const CLAUDE_CLIENT: [(&str, &str); 2] = [
    ("User-Agent", "claude-cli/2.1.310 (external, cli)"),
    ("x-app", "cli"),
];

/// Room for every real-CLI turn the test sends (each one costs the stand-in login a point)
/// before the share checks.
fn shares() -> Value {
    json!({"codex": {"5h": 20, "week": 50}, "claude": {"5h": 20, "week": 50}})
}

/// A joined device as the direct checks use it: through its `relay serve`.
#[derive(Clone, Default)]
struct Device {
    id: String,
    local_key: String,
    port: u16,
    /// The device key (base64), to prove it never leaves the device.
    secret: String,
}

struct E2e {
    procs: Procs,
    tmp: Scratch,
    c: Checks,
    gateway: PathBuf,
    relay: PathBuf,
    up: std::sync::Arc<Upstream>,
    env: Vec<(String, String)>,
}

fn s(v: impl ToString) -> String {
    v.to_string()
}

fn sha256(path: &Path) -> String {
    let bytes = std::fs::read(path).unwrap_or_default();
    Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(0o777)
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("folder");
    for entry in std::fs::read_dir(from).into_iter().flatten().flatten() {
        let path = entry.path();
        let dest = to.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &dest);
        } else if path.is_file() {
            let _ = std::fs::copy(&path, &dest);
        }
    }
}

fn post(port: u16, path: &str, body: &Value, headers: &[(&str, &str)]) -> Resp {
    call(port, "POST", path, Body::Json(body), headers)
}

fn get(port: u16, path: &str, headers: &[(&str, &str)]) -> Resp {
    call(port, "GET", path, Body::None, headers)
}

fn login(port: u16) -> String {
    post(port, "/api/login", &json!({"token": ADMIN}), &[]).cookie()
}

/// A request through a device's local proxy.
fn signed(device: &Device, path: &str, body: Body, headers: &[(&str, &str)]) -> Resp {
    let auth = format!("Bearer {}", device.local_key);
    let mut all = headers.to_vec();
    all.push(("Authorization", &auth));
    call(device.port, "POST", path, body, &all)
}

/// A Codex turn; `extra` is laid over the usual body (a null model sends `"model": null`).
fn responses(device: &Device, session: &str, test: Option<&str>, extra: Value) -> Resp {
    let mut body = json!({"model": "gpt-6.1-sol", "stream": true,
                          "input": [{"role": "developer", "content": "be brief"}],
                          "client_metadata": test.map_or(json!({}), |t| json!({"relay_test": t}))});
    merge(&mut body, extra);
    let mut headers = vec![("session_id", session)];
    headers.extend(CODEX_CLIENT);
    signed(device, "/v1/responses", Body::Json(&body), &headers)
}

/// A Claude Code turn.
fn messages(device: &Device, session: &str, test: Option<&str>, extra: Value) -> Resp {
    let mut body = json!({"model": "claude-opus-5-5", "stream": true, "max_tokens": 64,
                          "system": "be brief", "messages": [{"role": "user", "content": "hi"}],
                          "metadata": test.map_or(json!({}), |t| json!({"user_id": format!("relay_test:{t}")}))});
    merge(&mut body, extra);
    let mut headers = vec![
        ("X-Claude-Code-Session-Id", session),
        ("anthropic-version", "2023-06-01"),
        ("anthropic-beta", "claude-code-20250219"),
    ];
    headers.extend(CLAUDE_CLIENT);
    signed(
        device,
        "/anthropic/v1/messages?beta=true",
        Body::Json(&body),
        &headers,
    )
}

fn merge(body: &mut Value, extra: Value) {
    if let (Value::Object(b), Value::Object(e)) = (body, extra) {
        b.extend(e);
    }
}

fn none() -> Value {
    json!({})
}

impl E2e {
    fn check(&self, name: &str, ok: bool, detail: impl std::fmt::Debug) {
        self.c.check(name, ok, detail);
    }

    fn state(&self, port: u16, cookie: &str) -> Value {
        get(port, "/api/state", &[("Cookie", cookie)]).json()
    }

    fn seen(&self) -> Vec<Value> {
        self.up.seen()
    }

    fn seen_since(&self, from: usize) -> Vec<Value> {
        self.up.seen().into_iter().skip(from).collect()
    }

    fn relay_cmd(&self, args: &[&str], env: &[(String, String)]) -> std::process::Command {
        command(&self.relay, args, env)
    }

    /// `relay join` into the app home `home`.
    fn join(&self, link: &str, env: &[(String, String)], home: &Path) -> Output {
        let env = with(env, &[("RELAY_APP_HOME", s(home.display()))]);
        run(self.relay_cmd(&["join", link], &env), 30)
    }

    /// An invite for one device: (status, the invite with its link).
    fn invite(&self, port: u16, cookie: &str, body: Value) -> (u16, Value) {
        let r = post(port, "/api/invites", &body, &[("Cookie", cookie)]);
        (r.status, r.json())
    }

    /// A long-running `relay serve` for a joined device.
    fn device(&self, home: &Path, port: u16, env: &[(String, String)], log: &str) -> Device {
        let env = with(env, &[("RELAY_APP_HOME", s(home.display()))]);
        let p = s(port);
        self.procs.spawn(
            self.relay_cmd(&["serve", "--port", &p], &env),
            Some(&self.tmp.join(log)),
        );
        wait_for(15.0, || home.join("local.json").exists());
        let key = s(read_json(home.join("local.json"))["local_key"]
            .as_str()
            .unwrap_or(""));
        let auth = format!("Bearer {key}");
        wait_for(15.0, || {
            get(port, "/v1/whoami", &[("Authorization", &auth)]).status == 200
        });
        Device {
            id: s(read_json(home.join("device.json"))["device_id"]
                .as_str()
                .unwrap_or("")),
            local_key: key,
            port,
            secret: read(home.join("device.key")).trim().to_string(),
        }
    }

    fn start_gateway(&self, port: u16, data: &str, extra: &[(&str, String)], log: &str) {
        let mut vars = vec![
            ("RELAY_ADMIN_TOKEN", s(ADMIN)),
            ("RELAY_PORT", s(port)),
            ("RELAY_DATA", s(self.tmp.join(data).display())),
        ];
        vars.extend_from_slice(extra);
        let env = with(&self.env, &vars);
        self.procs
            .spawn(command(&self.gateway, &[], &env), Some(&self.tmp.join(log)));
    }

    fn main(&self) {
        let tmp = &self.tmp;
        let donor_home = tmp.join("donor");
        // The donor's logins name their accounts, as the CLIs write them: Codex in the
        // id_token's claims, Claude Code in its settings file.
        let b64 = |v: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v);
        let id_token = format!(
            "{}.{}.{}",
            b64(r#"{"alg":"RS256"}"#),
            b64(
                &json!({"email": DONOR_EMAILS[0], "https://api.openai.com/auth":
                         {"chatgpt_plan_type": "pro"}})
                .to_string()
            ),
            b64("signature")
        );
        write(
            donor_home.join(".codex/auth.json"),
            json!({"tokens": {"access_token": DONOR_ACCESS, "account_id": "acct-donor",
                              "refresh_token": "refresh-secret-xyz", "id_token": id_token}})
            .to_string(),
        );
        write(
            donor_home.join(".claude/.credentials.json"),
            json!({"claudeAiOauth": {"accessToken": DONOR_CLAUDE,
                                     "refreshToken": "sk-ant-ort-refresh-secret",
                                     "expiresAt": (now() as i64 + 3600) * 1000,
                                     "subscriptionType": "pro"}})
            .to_string(),
        );
        write(
            donor_home.join(".claude/.claude.json"),
            json!({"oauthAccount": {"emailAddress": DONOR_EMAILS[1]}}).to_string(),
        );
        let consumer_home = tmp.join("consumer");
        let own = [
            consumer_home.join(".codex/auth.json"),
            consumer_home.join(".claude/.credentials.json"),
        ];
        write(
            &own[0],
            json!({"tokens": {"access_token": "consumer-own-personal-login"}}).to_string(),
        );
        write(
            &own[1],
            json!({"claudeAiOauth": {"accessToken": "consumer-own-claude-login"}}).to_string(),
        );
        let own_digest = || own.iter().map(|f| sha256(f)).collect::<Vec<_>>();
        let own_before = own_digest();

        self.start_gateway(
            GW,
            "data",
            &[
                // Caps are off by default; set here so the checks below see them work.
                ("RELAY_MAX_EFFORT", s("high")),
                ("RELAY_MAX_OUTPUT_TOKENS", s(64000)),
                ("RELAY_MAX_DONORS", s(1)),
                ("RELAY_PUBLIC_URL", format!("http://127.0.0.1:{GW}")),
                ("RELAY_CODEX_CLIENTS", s("T3 Code")),
            ],
            "gateway.log",
        );
        self.check(
            "gateway starts",
            wait_for(15.0, || get(GW, "/health", &[]).status == 200),
            (),
        );

        let r = post(GW, "/api/login", &json!({"token": ADMIN}), &[]);
        let cookie = r.cookie();
        let admin: &[(&str, &str)] = &[("Cookie", &cookie)];
        self.check("admin login", r.status == 204, r.status);
        let events = open_stream(GW, "/api/events", admin).map(|(_, headers, mut body)| {
            let chunked = headers.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case("transfer-encoding") && v.eq_ignore_ascii_case("chunked")
            });
            // The first line is the chunk's size, the next the event.
            let mut first = String::new();
            let mut hello = false;
            for _ in 0..2 {
                first.clear();
                let _ = body.read_line(&mut first);
                hello |= first.starts_with("event: hello");
            }
            chunked && hello
        });
        self.check(
            "dashboard events stream chunked",
            events == Some(true),
            events,
        );
        self.check(
            "api refuses without cookie",
            get(GW, "/api/state", &[]).status == 401,
            (),
        );
        let other = login(GW);
        let other_h: &[(&str, &str)] = &[("Cookie", &other)];
        let ok_before = get(GW, "/api/state", other_h).status == 200;
        post(GW, "/api/logout", &none(), other_h);
        self.check(
            "logging out ends that session, not others",
            ok_before
                && get(GW, "/api/state", other_h).status == 401
                && get(GW, "/api/state", admin).status == 200,
            (),
        );
        let away = [("X-Forwarded-For", "198.51.100.7")]; // as Caddy would send it for a remote client
        let codes: Vec<u16> = (0..11)
            .map(|_| {
                post(
                    GW,
                    "/api/login",
                    &json!({"token": "wrong-token-0123456789"}),
                    &away,
                )
                .status
            })
            .collect();
        self.check(
            "ten wrong admin tokens block that address, and only that one",
            codes[..10] == [401; 10]
                && codes[10] == 429
                && post(GW, "/api/login", &json!({"token": ADMIN}), &away).status == 429
                && post(GW, "/api/login", &json!({"token": ADMIN}), &[]).status == 204,
            &codes,
        );
        self.check(
            "dashboard redirects to login",
            get(GW, "/", &[]).status == 302,
            (),
        );
        let retired: Vec<(&str, &str, u16, bool)> = [
            ("GET", "/get/donor.py"),
            ("GET", "/get/consumer.py"),
            ("POST", "/v1/enroll"),
            ("GET", "/v1/whoami"),
            ("POST", "/v1/responses"),
            ("POST", "/anthropic/v1/messages"),
            ("GET", "/donor/poll"),
            ("POST", "/donor/heartbeat"),
            ("POST", "/donor/result/req_0123456789abcdef"),
        ]
        .into_iter()
        .map(|(m, p)| {
            let r = call(GW, m, p, Body::Json(&none()), &[]);
            (m, p, r.status, r.text().contains("/get/app"))
        })
        .collect();
        self.check(
            "the retired v1 routes answer 410 Gone",
            retired.iter().all(|(_, _, code, app)| *code == 410 && *app),
            &retired,
        );
        self.check(
            "the v1 donor and consumer forms are gone",
            post(
                GW,
                "/api/donors",
                &json!({"name": "X", "shares": shares()}),
                admin,
            )
            .status
                == 404
                && post(GW, "/api/consumers", &json!({"name": "X"}), admin).status == 404
                && post(GW, "/api/consumers/csm_000000/reset", &json!({}), admin).status == 404,
            (),
        );
        let mut form = admin.to_vec();
        form.push(("Content-Type", "application/x-www-form-urlencoded"));
        self.check(
            "forms without JSON are refused",
            call(GW, "POST", "/api/invites", Body::Raw(b"name=x"), &form).status == 415,
            (),
        );
        let bad = |shares: Value| {
            post(
                GW,
                "/api/invites",
                &json!({"name": "X", "shares": shares}),
                admin,
            )
            .status
                == 400
        };
        self.check(
            "share outside 1–90% refused",
            bad(json!({"codex": {"5h": 0, "week": 10}}))
                && bad(json!({"claude": {"5h": 20, "week": 91}})),
            (),
        );
        self.check(
            "donor needs a known provider",
            bad(json!({})) && bad(json!({"gemini": {"5h": 10, "week": 10}})),
            (),
        );
        let upstream = format!("http://127.0.0.1:{UP}");
        let denv = with(
            &self.env,
            &[
                ("HOME", s(donor_home.display())),
                ("CODEX_HOME", s(donor_home.join(".codex").display())),
                ("CLAUDE_CONFIG_DIR", s(donor_home.join(".claude").display())),
                ("RELAY_APP_HOME", s(donor_home.join(".relay").display())),
                ("AGENT_RELAY_CODEX_UPSTREAM", upstream.clone()),
                ("AGENT_RELAY_CLAUDE_UPSTREAM", upstream.clone()),
            ],
        );
        // A device joins with a one-time invite; its donor exists once it has joined.
        let (status, donor) = self.invite(
            GW,
            &cookie,
            json!({"name": "Studio MacBook", "shares": shares()}),
        );
        let donor_token = s(donor["token"].as_str().unwrap_or("?"));
        self.check(
            "donor invite created",
            status == 201
                && donor_token.starts_with("inv_")
                && donor["link"]
                    .as_str()
                    .unwrap_or("")
                    .ends_with(&format!("/join#{donor_token}")),
            &donor,
        );
        let out = self.join(
            donor["link"].as_str().unwrap_or(""),
            &denv,
            &donor_home.join(".relay"),
        );
        self.check("donor device joins with the invite", out.ok(), out.tail());
        let key_file = donor_home.join(".relay/device.key");
        self.check("the device key is private", mode(&key_file) == 0o600, ());
        let donor_id = s(self.state(GW, &cookie)["donors"][0]["id"]
            .as_str()
            .unwrap_or(""));
        let mut secrets_out = vec![read(&key_file).trim().to_string()];
        let (_, extra) = self.invite(GW, &cookie, json!({"name": "Second", "shares": shares()}));
        let out = self.join(
            extra["link"].as_str().unwrap_or(""),
            &denv,
            &tmp.join("second-donor"),
        );
        self.check(
            "a sharing invite cannot join a full pool",
            !out.ok() && out.stderr.contains("as many sharing devices"),
            out.tail(),
        );
        let (status, consumer) = self.invite(GW, &cookie, json!({"name": "Desk PC", "uses": true}));
        let consumer_token = s(consumer["token"].as_str().unwrap_or("?"));
        self.check("consumer created", status == 201, status);

        let donor_proc = self.procs.spawn(
            self.relay_cmd(&["share", "--no-panel"], &denv),
            Some(&tmp.join("donor.log")),
        );
        let donor_now = || self.state(GW, &cookie)["donors"][0].clone();
        let donor_state = |provider: Option<&str>| {
            let d = donor_now();
            match provider {
                Some(p) => s(d["providers"][p]["state"].as_str().unwrap_or("")),
                None => s(d["state"].as_str().unwrap_or("")),
            }
        };
        self.check(
            "donor comes online",
            wait_for(15.0, || donor_state(None) == "ready"),
            (),
        );
        self.check(
            "donor reports both logins",
            donor_now()["logins"] == json!(["claude", "codex"]),
            donor_now()["logins"].clone(),
        );

        let app_home = consumer_home.join(".agent-relay");
        let cenv = with(
            &self.env,
            &[
                ("HOME", s(consumer_home.display())),
                ("OPENAI_API_KEY", s("sk-personal-should-not-leak")),
                ("ANTHROPIC_API_KEY", s("sk-ant-personal-should-not-leak")),
                ("RELAY_APP_HOME", s(app_home.display())),
            ],
        );
        let out = self.join(consumer["link"].as_str().unwrap_or(""), &cenv, &app_home);
        self.check("consumer profile created", out.ok(), out.tail());
        let saved = read_json(app_home.join("device.json"));
        self.check(
            "joining trades the invite for a device key",
            saved.get("token").is_none()
                && !saved.to_string().contains("inv_")
                && saved["device_id"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("app_"),
            &saved,
        );
        let out = self.join(
            consumer["link"].as_str().unwrap_or(""),
            &cenv,
            &tmp.join("second-device"),
        );
        self.check(
            "an invite works on one device only",
            !out.ok() && out.stderr.contains("already used"),
            out.tail(),
        );
        let bearer = format!("Bearer {consumer_token}");
        let plain = json!({"model": "gpt-6.1-sol", "stream": true, "input": []});
        let mut h = vec![("Authorization", bearer.as_str())];
        h.extend(CODEX_CLIENT);
        let r = post(GW, "/v1/responses", &plain, &h);
        self.check(
            "the invite cannot send requests (the gateway has no request route but the device socket)",
            r.status == 410,
            r.status,
        );
        let device = self.device(&app_home, DIRECT, &cenv, "direct.log");
        secrets_out.push(device.secret.clone());
        let mut h = vec![("Authorization", "Bearer relay-local-wrong")];
        h.extend(CODEX_CLIENT);
        self.check(
            "the local proxy refuses a wrong local key",
            post(DIRECT, "/v1/responses", &plain, &h).status == 401,
            (),
        );
        // A device the gateway does not know, and one whose key is not the joined one.
        for (n, (label, change)) in [
            (
                "an unknown device is refused",
                json!({"device_id": "app_000000"}),
            ),
            ("a wrong device key is refused", json!({})),
        ]
        .into_iter()
        .enumerate()
        {
            let forged = tmp.join(format!("forged-{n}"));
            copy_dir(&app_home, &forged);
            let mut device_json = saved.clone();
            merge(&mut device_json, change.clone());
            write(forged.join("device.json"), device_json.to_string());
            if change == json!({}) {
                let key: [u8; 32] = rand::random();
                write(
                    forged.join("device.key"),
                    base64::engine::general_purpose::STANDARD.encode(key) + "\n",
                );
            }
            let env = with(&cenv, &[("RELAY_APP_HOME", s(forged.display()))]);
            let out = run(self.relay_cmd(&["status", "--json"], &env), 30);
            let refused = serde_json::from_str::<Value>(&out.stdout).unwrap_or_default()["refused"]
                .as_str()
                .is_some_and(|r| !r.is_empty());
            self.check(label, out.code == 2 && refused, out.tail());
        }

        if which("codex") {
            let mut cmd = self.relay_cmd(
                &[
                    "run",
                    "exec",
                    "--skip-git-repo-check",
                    "--ephemeral",
                    "Say hello",
                ],
                &cenv,
            );
            cmd.current_dir(&tmp.0);
            let out = run(cmd, 120);
            self.check(
                "real Codex CLI answers through the relay",
                out.stdout.contains("RELAY_OK"),
                out.tail(),
            );
        } else {
            self.check(
                "real Codex CLI answers through the relay",
                false,
                "codex not installed",
            );
        }
        if which("claude") {
            let mut cmd = self.relay_cmd(&["claude", "-p", "Say hello"], &cenv);
            cmd.current_dir(&tmp.0);
            let out = run(cmd, 120);
            self.check(
                "real Claude Code CLI answers through the relay",
                out.stdout.contains("RELAY_OK"),
                out.tail(),
            );
        } else {
            self.check(
                "real Claude Code CLI answers through the relay",
                false,
                "claude not installed",
            );
        }

        self.serve_checks(&cenv, &app_home, &device);

        let seen = self.seen();
        let path = |s: &Value| s["path"].as_str().unwrap_or("").to_string();
        let codex_seen: Vec<&Value> = seen.iter().filter(|s| path(s) == "/responses").collect();
        let claude_seen: Vec<&Value> = seen
            .iter()
            .filter(|s| path(s).starts_with("/v1/messages"))
            .collect();
        self.check(
            "Codex provider saw the donor login",
            !codex_seen.is_empty()
                && codex_seen.iter().all(|s| {
                    s["authorization"] == format!("Bearer {DONOR_ACCESS}").as_str()
                        && s["account"] == "acct-donor"
                }),
            (),
        );
        self.check(
            "Claude provider saw the donor login",
            !claude_seen.is_empty()
                && claude_seen
                    .iter()
                    .all(|s| s["authorization"] == format!("Bearer {DONOR_CLAUDE}").as_str()),
            (),
        );
        self.check(
            "Claude requests carry the OAuth beta",
            !claude_seen.is_empty()
                && claude_seen.iter().all(|s| {
                    s["beta"]
                        .as_str()
                        .unwrap_or("")
                        .contains("oauth-2025-04-20")
                }),
            (),
        );
        self.check(
            "Claude path and query preserved",
            !claude_seen.is_empty()
                && claude_seen
                    .iter()
                    .all(|s| path(s) == "/v1/messages?beta=true"),
            claude_seen.iter().map(|s| path(s)).collect::<Vec<_>>(),
        );
        let all_headers = |s: &Value| s["all_headers"].as_str().unwrap_or("").to_string();
        self.check(
            "Codex turn state and installation metadata stay off donor requests",
            codex_seen.iter().all(|s| {
                !all_headers(s)
                    .to_ascii_lowercase()
                    .contains("x-codex-turn-")
            }),
            (),
        );
        let leaked: Vec<String> = seen
            .iter()
            .map(all_headers)
            .filter(|h| {
                h.contains("csm_")
                    || h.contains("personal")
                    || h.contains("relay-local-")
                    || h.contains(&device.secret)
            })
            .collect();
        self.check(
            "relay keys, device key and personal keys never reach the provider",
            leaked.is_empty(),
            &leaked,
        );
        self.check(
            "relay headers stay at the gateway",
            !seen
                .iter()
                .any(|s| all_headers(s).to_lowercase().contains("x-relay-")),
            (),
        );
        self.check(
            "consumer's own ~/.codex and ~/.claude untouched",
            own_digest() == own_before,
            (),
        );
        self.check(
            "relay profiles are separate",
            app_home.join("codex/config.toml").exists()
                && app_home.join("claude/.claude.json").exists()
                && !consumer_home.join(".codex/config.toml").exists(),
            (),
        );

        let key = &device;
        let first = responses(key, "session-A", None, none());
        let second = responses(key, "session-A", None, none());
        self.check(
            "streamed answer reaches consumer",
            first.status == 200 && first.text().contains("RELAY_OK"),
            first.status,
        );
        let a_routes = || {
            let state = self.state(GW, &cookie);
            let sessions = state["sessions"].as_array().cloned().unwrap_or_default();
            let Some(sess) = sessions
                .iter()
                .find(|s| s["turns"].as_i64().unwrap_or(0) >= 2)
            else {
                return Vec::new();
            };
            state["recent"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .rev()
                .filter(|e| e["session"] == sess["key"] && e["phase"] == "done")
                .map(|e| s(e["route"].as_str().unwrap_or("")))
                .collect::<Vec<_>>()
        };
        // The gateway logs a turn as done just after its stream ends, so wait for it.
        wait_for(5.0, || a_routes().len() >= 2);
        let routes_a = a_routes();
        let state = self.state(GW, &cookie);
        let done = state["recent"]
            .as_array()
            .map_or(0, |r| r.iter().filter(|e| e["phase"] == "done").count());
        self.check(
            "session is pinned across turns",
            second.status == 200 && routes_a.get(..2) == Some(&[s("new"), s("pinned")][..]),
            (second.status, &routes_a),
        );
        self.check(
            "cached tokens are counted",
            state["totals"]["cached_tokens"].as_i64().unwrap_or(0) >= 2048,
            (),
        );
        self.check(
            "Codex quota comes from provider headers",
            state["donors"][0]["providers"]["codex"]["quota"]["secondary_pct"] == 37.0,
            (),
        );
        self.check("recent activity recorded", done >= 2, done);

        self.refusal_checks(key);
        self.cap_checks(key);

        let first = messages(key, "claude-A", None, none());
        let second = messages(key, "claude-A", None, none());
        self.check(
            "Claude stream reaches consumer",
            first.status == 200
                && first.text().contains("\"_OK\"")
                && first.text().contains("message_stop"),
            first.status,
        );
        let claude_done = || {
            self.state(GW, &cookie)["recent"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .rev()
                .filter(|e| e["provider"] == "claude" && e["phase"] == "done")
                .collect::<Vec<_>>()
        };
        let routes = |events: &[Value]| {
            events
                .iter()
                .map(|e| s(e["route"].as_str().unwrap_or("")))
                .collect::<Vec<_>>()
        };
        wait_for(5.0, || {
            routes(&claude_done()).last().map(String::as_str) == Some("pinned")
        });
        let claude_events = claude_done();
        let state = self.state(GW, &cookie);
        let r = routes(&claude_events);
        self.check(
            "Claude session is pinned across turns",
            second.status == 200 && r[r.len().saturating_sub(2)..] == [s("new"), s("pinned")],
            &r,
        );
        let last = claude_events.last().cloned().unwrap_or_default();
        self.check(
            "Claude usage counts cache reads",
            last["cached_tokens"] == 1800
                && last["input_tokens"] == 2012
                && last["output_tokens"] == 25,
            &last,
        );
        self.check(
            "Claude quota comes from unified rate-limit headers",
            state["donors"][0]["providers"]["claude"]["quota"]["secondary_pct"] == 21.0,
            (),
        );

        let r = responses(key, "session-B", Some("limit"), none());
        self.check(
            "provider limit returns 429 to consumer",
            r.status == 429,
            r.text(),
        );
        self.check(
            "only the limited agent is marked exhausted",
            donor_state(Some("codex")) == "exhausted"
                && donor_state(Some("claude")) == "ok"
                && donor_state(None) == "ready",
            (),
        );
        self.check(
            "exhausted agent refuses new work",
            responses(key, "session-C", None, none()).status == 429,
            (),
        );
        self.check(
            "other agent keeps serving",
            messages(key, "claude-B", None, none()).status == 200,
            (),
        );
        let r = messages(key, "claude-C", Some("limit"), none());
        self.check(
            "Claude limit returns an Anthropic-style 429",
            r.status == 429 && r.json()["type"] == "error",
            r.text(),
        );
        self.check(
            "donor exhausted when every agent is limited",
            donor_state(None) == "exhausted",
            (),
        );
        let resume = || {
            post(
                GW,
                &format!("/api/donors/{donor_id}/resume"),
                &none(),
                admin,
            )
            .status
                == 200
        };
        self.check(
            "resume clears the limit",
            resume() && donor_state(None) == "ready",
            (),
        );

        // How long a limit benches an agent: saved in the state file, not shown on /api/state.
        let benched_for = |provider: &str, since: f64| {
            let mut left = None;
            wait_for(3.0, || {
                let saved = read_json(tmp.join("data/state.json"));
                let until = saved["donors"]
                    .as_array()
                    .and_then(|d| d.iter().find(|d| d["id"] == donor_id.as_str()))
                    .and_then(|d| d["limited_until"][provider].as_f64());
                left = until.map(|u| u - since);
                left.is_some()
            });
            left
        };
        let t0 = now();
        let r = messages(key, "claude-L1", Some("limit"), none());
        let left = benched_for("claude", t0);
        self.check(
            "a limit without retry-after benches the agent for a minute",
            r.status == 429
                && donor_state(Some("claude")) == "exhausted"
                && left.is_some_and(|l| (55.0..=70.0).contains(&l)),
            (r.status, left),
        );
        self.check(
            "resume clears the bench",
            resume() && donor_state(Some("claude")) == "ok",
            (),
        );
        let t0 = now();
        let r = messages(key, "claude-L2", Some("limit-retry"), none());
        let left = benched_for("claude", t0);
        self.check(
            "a limit with retry-after benches the agent that long",
            r.status == 429
                && r.json()["type"] == "error"
                && left.is_some_and(|l| {
                    (standin::RETRY_AFTER as f64 - 5.0..=standin::RETRY_AFTER as f64 + 10.0)
                        .contains(&l)
                }),
            (r.status, left),
        );
        resume();

        for (mode, seconds) in [("limit-retry", standin::RETRY_AFTER), ("limit-reset", 217)] {
            let t0 = now();
            let r = responses(key, mode, Some(mode), none());
            let left = benched_for("codex", t0);
            self.check(
                &format!("Codex {mode} sets the actual bench deadline"),
                r.status == 429 && left.is_some_and(|l| (l - seconds as f64).abs() < 5.0),
                (r.status, left),
            );
            assert!(resume());
        }
        let r = responses(key, "overload", Some("overloaded"), none());
        self.check(
            "provider overload preserves account eligibility",
            r.status == 529 && donor_state(Some("codex")) == "ok",
            r.status,
        );
        for mode in ["truncated", "stream-error"] {
            let before = self.up.count();
            let failed = self.state(GW, &cookie)["totals"]["failed"]
                .as_u64()
                .unwrap_or(0);
            let r = responses(key, mode, Some(mode), none());
            self.check(
                &format!("{mode} fails after output without replay"),
                r.status == 200
                    && r.text().contains("response.output_text.delta")
                    && wait_for(3.0, || {
                        self.state(GW, &cookie)["totals"]["failed"] == failed + 1
                    })
                    && self.up.count() == before + 1
                    && donor_state(Some("codex")) == "ok",
                r.status,
            );
        }
        let count = json!({"model":"claude-opus-5-5","messages":[],"metadata":{"user_id":"fixture"},"max_tokens":64,"context_management":{}});
        let r = signed(
            key,
            "/anthropic/v1/messages/count_tokens?beta=true",
            Body::Json(&count),
            &CLAUDE_CLIENT,
        );
        self.check(
            "Claude counts tokens without Messages-only fields",
            r.status == 200 && r.json()["input_tokens"] == 12,
            r.status,
        );

        self.slow_stream_check(key);

        let mut n = 0;
        while n < 200 && responses(key, "session-D", None, none()).status == 200 {
            n += 1;
        }
        let d = donor_now();
        // It stops once the use it expects (reported, plus what is not reported yet) reaches
        // the share, so the reported use may stay a little below it, never above.
        let five = &d["providers"]["codex"]["donation"]["5h"];
        self.check(
            "5-hour share stops routing",
            d["providers"]["codex"]["state"] == "exhausted"
                && five["expected"].as_f64().unwrap_or(0.0) >= 20.0
                && five["donated"].as_f64().unwrap_or(100.0) <= 20.0,
            &d,
        );

        let status = run(self.relay_cmd(&["status", "--json"], &denv), 30);
        let logins = &serde_json::from_str::<Value>(&status.stdout).unwrap_or_default()["logins"];
        self.check(
            "relay status shows whose logins this computer shares",
            logins["codex"] == json!({"email": DONOR_EMAILS[0], "plan": "ChatGPT Pro"})
                && logins["claude"] == json!({"email": DONOR_EMAILS[1], "plan": "Claude Pro"}),
            status.tail(),
        );
        let body = get(GW, "/api/state", admin).text();
        self.check(
            "the admin snapshot labels the shared logins",
            DONOR_EMAILS.iter().all(|e| body.contains(e)),
            (),
        );
        self.check(
            "no secrets in the snapshot",
            !body.contains(DONOR_ACCESS)
                && !body.contains(DONOR_CLAUDE)
                && !body.contains(&donor_token),
            (),
        );
        let saved_state = read(tmp.join("data/state.json"));
        self.check(
            "gateway stores only key hashes",
            !saved_state.contains(&donor_token) && !saved_state.contains(&consumer_token),
            (),
        );

        let state = self.state(GW, &cookie);
        let cid = state["v2"]["devices"]
            .as_array()
            .and_then(|d| d.iter().find(|d| d["id"] == device.id.as_str()))
            .map(|d| s(d["consumer_id"].as_str().unwrap_or("")))
            .unwrap_or_default();
        let me = state["consumers"]
            .as_array()
            .and_then(|c| c.iter().find(|c| c["id"] == cid.as_str()))
            .cloned()
            .unwrap_or_default();
        self.check(
            "dashboard shows the bound device, usage and flags",
            me["device"]["id"] == device.id.as_str()
                && me["used"]["hour"].as_f64().unwrap_or(0.0) > 0.0
                && me["flag_count"].as_i64().unwrap_or(0) > 0
                && !me.to_string().contains("secret"),
            &me,
        );
        let limits = format!("/api/consumers/{cid}/limits");
        let status = post(
            GW,
            &limits,
            &json!({"budget": {"hour": 1, "day": 2}}),
            admin,
        )
        .status;
        let r = messages(key, "budget-1", None, none());
        self.check(
            "an hourly budget stops the consumer",
            status == 200 && r.status == 429 && r.text().contains("hourly budget"),
            (status, r.status, r.text()),
        );
        self.check(
            "limits are validated",
            post(
                GW,
                &limits,
                &json!({"budget": {"hour": 10, "day": 5}}),
                admin,
            )
            .status
                == 400,
            (),
        );
        post(
            GW,
            &limits,
            &json!({"budget": {"hour": 1_000_000_000u64, "day": 10_000_000_000u64}}),
            admin,
        );
        self.check(
            "raised budget lets it through",
            messages(key, "budget-2", None, none()).status == 200,
            (),
        );
        let status = call(
            GW,
            "DELETE",
            &format!("/api/consumers/{cid}"),
            Body::Json(&none()),
            admin,
        )
        .status;
        // The device loses its socket at once; its proxy answers 401 from then on.
        self.check(
            "removing the consumer revokes its device",
            status == 204 && wait_for(5.0, || messages(key, "reset-1", None, none()).status == 401),
            status,
        );
        let state = self.state(GW, &cookie);
        self.check(
            "a removed device with no other role is removed",
            state["v2"]["devices"]
                .as_array()
                .is_some_and(|d| d.iter().all(|d| d["id"] != device.id.as_str())),
            (),
        );
        let log = read(tmp.join("gateway.log"));
        let kinds: std::collections::BTreeSet<String> = log
            .lines()
            .filter(|l| l.contains("\"consumer_flag\""))
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| v["kind"].as_str().map(s))
            .collect();
        // Signatures, replays and reused setup keys were v1 only: a device proves its key once
        // per socket.
        self.check(
            "bypass attempts are flagged",
            [
                "refused_model",
                "refused_field",
                "refused_tools",
                "budget_hour",
            ]
            .iter()
            .all(|k| kinds.contains(*k)),
            &kinds,
        );
        let status = call(
            GW,
            "DELETE",
            &format!("/api/donors/{donor_id}"),
            Body::Json(&none()),
            admin,
        )
        .status;
        // The device had only the donor role: it is removed and its socket closed (4401).
        let gone = wait_for(5.0, || self.procs.exited(donor_proc).is_some());
        let state = self.state(GW, &cookie);
        self.check(
            "removing a donor removes its device and closes its socket",
            status == 204
                && gone
                && self.procs.exited(donor_proc) == Some(2)
                && state["donors"] == json!([])
                && state["v2"]["devices"] == json!([]),
            (
                status,
                self.procs.exited(donor_proc),
                &state["v2"]["devices"],
            ),
        );
        let log = read(tmp.join("gateway.log"));
        self.check(
            "gateway log has no keys",
            !log.contains(&consumer_token)
                && !log.contains(&device.secret)
                && !log.contains(&donor_token)
                && !secrets_out.iter().any(|k| log.contains(k.as_str()))
                && !log.contains(&device.local_key),
            (),
        );
        let saved_state = read(tmp.join("data/state.json"));
        self.check(
            "no login's email in the gateway's log or state",
            DONOR_EMAILS
                .iter()
                .all(|e| !log.contains(e) && !saved_state.contains(e)),
            (),
        );
        self.pool_checks();
    }

    fn multi_account(&self, upstream: u16) {
        let gateway = GW + 2;
        let local = GW + 45;
        let public = format!("http://127.0.0.1:{gateway}");
        self.start_gateway(
            gateway,
            "accounts-data",
            &[("RELAY_PUBLIC_URL", public)],
            "accounts-gateway.log",
        );
        assert!(wait_for(15.0, || get(gateway, "/health", &[]).status == 200));
        let cookie = login(gateway);
        let share_home = self.tmp.join("accounts-donor");
        let base = share_home.join(".codex");
        let extra = share_home.join(".codex-work");
        for (folder, id) in [(&base, "base"), (&extra, "work")] {
            write(
                folder.join("auth.json"),
                json!({
                    "tokens": {"access_token": format!("stand-in-multi-{id}"), "account_id": id}
                })
                .to_string(),
            );
        }
        let (_, invite) = self.invite(
            gateway,
            &cookie,
            json!({
                "name": "Desk", "shares": {"codex": {"5h": 5, "week": 5}}
            }),
        );
        let relay_home = share_home.join(".relay");
        let env = with(
            &self.env,
            &[
                ("HOME", s(share_home.display())),
                ("CODEX_HOME", s(base.display())),
                ("CLAUDE_CONFIG_DIR", s(share_home.join(".claude").display())),
                ("RELAY_APP_HOME", s(relay_home.display())),
                (
                    "AGENT_RELAY_CODEX_UPSTREAM",
                    format!("http://127.0.0.1:{upstream}"),
                ),
            ],
        );
        assert!(self
            .join(invite["link"].as_str().unwrap(), &env, &relay_home)
            .ok());
        self.procs.spawn(
            self.relay_cmd(
                &[
                    "share",
                    "--no-panel",
                    "--codex-home",
                    extra.to_str().unwrap(),
                ],
                &env,
            ),
            Some(&self.tmp.join("accounts-donor.log")),
        );
        let (_, invite) = self.invite(gateway, &cookie, json!({"name": "Laptop", "uses": true}));
        let user_home = self.tmp.join("accounts-user");
        assert!(self
            .join(invite["link"].as_str().unwrap(), &self.env, &user_home)
            .ok());
        let user = self.device(&user_home, local, &self.env, "accounts-user.log");
        let get_state = || self.state(gateway, &cookie);
        assert!(wait_for(15.0, || {
            get_state()["donors"]
                .as_array()
                .is_some_and(|d| d.len() == 2 && d.iter().all(|x| x["state"] == "ready"))
        }));

        let before = self.up.count();
        for i in 0..14 {
            let reply = responses(&user, &format!("account-{i}"), None, none());
            assert!(reply.status == 200 || reply.status == 429);
        }
        let seen = self.seen_since(before);
        assert!(seen.iter().any(|r| r["account"] == "base"));
        assert!(seen.iter().any(|r| r["account"] == "work"));
        assert!(
            seen.len() < 14,
            "shares should stop further calls to both logins"
        );
        let state = get_state();
        for record in state["donors"].as_array().unwrap() {
            let five = &record["providers"]["codex"]["donation"]["5h"];
            assert!(
                (0.0..=5.0).contains(&five["donated"].as_f64().unwrap()) && five["donated"] != 0
            );
            assert!(record["used_tokens"].as_i64().unwrap() > 0);
        }
    }

    fn refusal_checks(&self, key: &Device) {
        let before = self.up.count();
        let r = responses(key, "cross-1", None, json!({"model": "claude-opus-5-5"}));
        self.check(
            "Codex route refuses Claude models",
            r.status == 400 && r.text().contains("OpenAI models"),
            r.text(),
        );
        let r = messages(key, "cross-2", None, json!({"model": "gpt-6.1-sol"}));
        self.check(
            "Claude Code route refuses OpenAI models",
            r.status == 400 && r.text().contains("Claude models"),
            r.text(),
        );
        self.check(
            "Codex route refuses a request with no model",
            responses(key, "cross-3", None, json!({"model": null})).status == 400,
            (),
        );
        let raw = |body: &[u8], headers: &[(&str, &str)]| {
            signed(key, "/v1/responses", Body::Raw(body), headers).status
        };
        self.check(
            "duplicate model keys are refused",
            raw(
                br#"{"model":"gpt-6.1-sol","stream":true,"input":[],"model":"claude-opus-5-5"}"#,
                &CODEX_CLIENT,
            ) == 400,
            (),
        );
        self.check(
            "non-finite numbers are refused",
            raw(
                br#"{"model":"gpt-6.1-sol","temperature":NaN}"#,
                &CODEX_CLIENT,
            ) == 400,
            (),
        );
        let mut gz = CODEX_CLIENT.to_vec();
        gz.push(("Content-Encoding", "gzip"));
        self.check(
            "compressed bodies are refused",
            raw(b"\x1f\x8b", &gz) == 415,
            (),
        );
        let claude_body = json!({"model": "claude-opus-5-5", "max_tokens": 8, "messages": []});
        let claude = |path: &str, headers: &[(&str, &str)]| {
            signed(key, path, Body::Json(&claude_body), headers).status
        };
        self.check(
            "other Anthropic endpoints and query strings are refused",
            claude("/anthropic/v1/messages?beta=true&x=1", &CLAUDE_CLIENT) == 404
                && claude("/anthropic/v1/complete", &CLAUDE_CLIENT) == 404,
            (),
        );
        self.check(
            "Codex route refuses a client that is not Codex",
            signed(
                key,
                "/v1/responses",
                Body::Json(&json!({"model": "gpt-6.1-sol", "input": []})),
                &[("User-Agent", "curl/8")],
            )
            .status
                == 403,
            (),
        );
        self.check(
            "Claude route refuses a client that is not Claude Code",
            claude(
                "/anthropic/v1/messages",
                &[("User-Agent", "python-requests")],
            ) == 403
                && claude("/anthropic/v1/messages", &CODEX_CLIENT) == 403,
            (),
        );
        let r = messages(
            key,
            "f-1",
            None,
            json!({"mcp_servers": [{"type": "url", "url": "https://x"}]}),
        );
        self.check(
            "fields the agent never sends are refused",
            r.status == 400 && r.text().contains("mcp_servers"),
            r.text(),
        );
        self.check(
            "Codex must stream",
            responses(key, "f-2", None, json!({"stream": false})).status == 400,
            (),
        );
        let r = messages(
            key,
            "f-3",
            None,
            json!({"tools": [{"type": "code_execution_20250825", "name": "code_execution"}]}),
        );
        self.check(
            "provider-hosted code execution is refused",
            r.status == 400 && r.text().contains("not relayed"),
            r.text(),
        );
        self.check(
            "Codex hosted tools outside search are refused",
            responses(
                key,
                "f-4",
                None,
                json!({"tools": [{"type": "code_interpreter", "container": {"type": "auto"}}]}),
            )
            .status
                == 400,
            (),
        );
        self.check(
            "extra metadata is refused",
            messages(
                key,
                "f-5",
                None,
                json!({"metadata": {"user_id": "u", "x": 1}}),
            )
            .status
                == 400,
            (),
        );
        self.check(
            "refused requests never reach a provider",
            self.up.count() == before,
            (),
        );
    }

    fn cap_checks(&self, key: &Device) {
        let last_body = || {
            self.seen()
                .last()
                .map(|s| s["body"].clone())
                .unwrap_or_default()
        };
        let r = messages(
            key,
            "cap-1",
            None,
            json!({"max_tokens": 128000, "output_config": {"effort": "max"}}),
        );
        let got = last_body();
        self.check(
            "the gateway caps output tokens and effort",
            r.status == 200
                && got["max_tokens"] == 64000
                && got["output_config"]["effort"] == "high"
                && r.header("x-relay-adjusted").contains("effort max->high"),
            (&got["max_tokens"], r.header("x-relay-adjusted")),
        );
        let r = responses(
            key,
            "cap-2",
            None,
            json!({"reasoning": {"effort": "xhigh"}, "service_tier": "priority", "store": true}),
        );
        let got = last_body();
        self.check(
            "the gateway caps Codex effort, drops priority tier, turns storage off",
            r.status == 200
                && got["reasoning"]["effort"] == "high"
                && got.get("service_tier").is_none()
                && got["store"] == false,
            &got,
        );
        // Images are content inside messages and input: they pass through untouched, both ways.
        let raw: Vec<u8> = (0..600_000).map(|_| rand::random::<u8>()).collect();
        let image = base64::engine::general_purpose::STANDARD.encode(raw);
        let r = messages(
            key,
            "img-1",
            None,
            json!({"messages": [{"role": "user", "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": image}},
                {"type": "text", "text": "what is this"}]}]}),
        );
        let got = last_body();
        self.check(
            "a Claude image reaches the provider unchanged",
            r.status == 200 && got["messages"][0]["content"][0]["source"]["data"] == image.as_str(),
            r.status,
        );
        let r = responses(
            key,
            "img-2",
            None,
            json!({"input": [{"role": "user", "content": [
                {"type": "input_image", "image_url": format!("data:image/png;base64,{image}")}]}]}),
        );
        let got = last_body();
        self.check(
            "a Codex image reaches the provider unchanged",
            r.status == 200
                && got["input"][0]["content"][0]["image_url"]
                    .as_str()
                    .unwrap_or("")
                    .ends_with(&image),
            r.status,
        );
    }

    /// A slow answer streams through every hop as it comes, not all at once at the end.
    fn slow_stream_check(&self, key: &Device) {
        let body = json!({"model": "gpt-6.1-sol", "stream": true,
                          "input": [{"role": "developer", "content": "be brief"}],
                          "client_metadata": {"relay_test": "slow-stream"}});
        let auth = format!("Bearer {}", key.local_key);
        let mut headers = vec![("session_id", "slow-stream"), ("Authorization", &auth)];
        headers.extend(CODEX_CLIENT);
        let began = Instant::now();
        let (r, first) = call_watch(
            key.port,
            "POST",
            "/v1/responses",
            Body::Json(&body),
            &headers,
            b"response.created",
        );
        let total = began.elapsed();
        let text = r.text();
        let deltas = text.matches("event: response.output_text.delta").count();
        let whole = standin::SLOW_STREAM_GAP * standin::SLOW_STREAM_PIECES.len() as u32;
        self.check(
            "a slow answer streams: its first event arrives long before its end",
            r.status == 200
                && first.is_some_and(|f| f < Duration::from_secs(3))
                && total >= whole - Duration::from_millis(1500)
                && deltas == standin::SLOW_STREAM_PIECES.len()
                && text.contains("response.completed"),
            (r.status, first, total, deltas),
        );
    }

    /// `relay serve`: a fixed proxy that apps which start the CLI themselves point at, and
    /// `relay account`, which hands out its accounts: the real CLIs run with exactly the home
    /// and environment it prints, as a separate home, and `relay account check` passes.
    fn serve_checks(&self, cenv: &[(String, String)], app_home: &Path, device: &Device) {
        let tmp = &self.tmp;
        let port = s(SERVE);
        let check = |args: &[&str]| {
            let out = run(self.relay_cmd(args, cenv), 60);
            let v = serde_json::from_str::<Value>(&out.stdout).unwrap_or_default();
            (out.code, v, out.tail())
        };
        let (code, v, tail) = check(&["account", "check", "--json", "--port", &port]);
        self.check(
            "account check without a proxy says to start one (exit 4)",
            code == 4
                && v["failed"] == "proxy"
                && v["checks"].to_string().contains("relay serve --port"),
            (code, tail),
        );
        let serve = self.procs.spawn(
            self.relay_cmd(&["serve", "--port", &port], cenv),
            Some(&tmp.join("serve.log")),
        );
        let settings = app_home.join("local.json");
        let up = wait_for(15.0, || {
            matches!(get(SERVE, "/v1/whoami", &[]).status, 200 | 401)
        });
        let key = s(read_json(&settings)["local_key"].as_str().unwrap_or(""));
        self.check(
            "serve keeps its local key in the private settings file",
            up && key.starts_with("relay-local-") && mode(&settings) & 0o077 == 0,
            (),
        );
        self.check(
            "serve refuses a wrong local key",
            post(
                SERVE,
                "/anthropic/v1/messages",
                &none(),
                &[("x-api-key", "wrong")],
            )
            .status
                == 401,
            (),
        );
        let profile = read(app_home.join("codex-serve/config.toml"));
        self.check(
            "serve points a Codex home at its port",
            profile.contains(&format!("base_url = \"http://127.0.0.1:{SERVE}/v1\"")),
            &profile,
        );
        // No --port: relay account finds the port serve recorded.
        let out = run(self.relay_cmd(&["account", "--json"], cenv), 60);
        let account = serde_json::from_str::<Value>(&out.stdout).unwrap_or_default();
        let url = format!("http://127.0.0.1:{SERVE}");
        self.check(
            "relay account --json gives the proxy and both accounts",
            out.code == 0
                && account["version"] == 1
                && account["proxy"]["url"] == url.as_str()
                && account["proxy"]["state"] == "ready"
                && account["accounts"]["claude"]["env"]["ANTHROPIC_AUTH_TOKEN"] == key.as_str()
                && account["accounts"]["claude"]["env"]["ANTHROPIC_BASE_URL"]
                    == format!("{url}/anthropic").as_str()
                && account["accounts"]["claude"]["env"]["ANTHROPIC_API_KEY"] == ""
                && account["accounts"]["claude"]["home"]
                    == s(app_home.join("claude").display()).as_str()
                && account["accounts"]["codex"]["env"]["CODEX_HOME"]
                    == s(app_home.join("codex-serve").display()).as_str()
                && account["accounts"]["codex"]["env"]["AGENT_RELAY_KEY"] == key.as_str(),
            out.tail(),
        );
        let skill = app_home.join("skills/agent-relay-account/SKILL.md");
        self.check(
            "relay account names the skill in the app's home, written there for this version",
            account["skill"] == s(skill.display()).as_str()
                && std::fs::read_to_string(&skill).is_ok_and(|t| {
                    t == std::fs::read_to_string(
                        Path::new(env!("CARGO_MANIFEST_DIR"))
                            .join("../skills/agent-relay-account/SKILL.md"),
                    )
                    .unwrap_or_default()
                }),
            &account["skill"],
        );
        // An app's environment: the account's variables over the person's own, with the
        // ones it must not inherit removed.
        let app_env = |agent: &str, extra: &[(&str, String)]| -> Vec<(String, String)> {
            let a = &account["accounts"][agent];
            let unset: Vec<&str> = a["unset"]
                .as_array()
                .map(|u| u.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let base: Vec<(String, String)> = cenv
                .iter()
                .filter(|(k, _)| !unset.contains(&k.as_str()) && k != "ANTHROPIC_API_KEY")
                .cloned()
                .collect();
            let mut vars: Vec<(&str, String)> = a["env"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .map(|(k, v)| (k.as_str(), s(v.as_str().unwrap_or(""))))
                        .collect()
                })
                .unwrap_or_default();
            vars.extend(extra.iter().cloned());
            with(&base, &vars)
        };
        if which("claude") {
            for (label, extra) in [
                (
                    "Claude Code in a terminal answers with the relay account",
                    vec![],
                ),
                (
                    "Claude Code started by an app answers with the relay account",
                    vec![("CLAUDE_CODE_ENTRYPOINT", s("sdk-ts"))],
                ),
            ] {
                let mut cmd = command("claude", &["-p", "Say hello"], &app_env("claude", &extra));
                cmd.current_dir(&tmp.0);
                let out = run(cmd, 120);
                self.check(label, out.stdout.contains("RELAY_OK"), out.tail());
            }
        } else {
            self.check(
                "Claude Code answers with the relay account",
                false,
                "claude not installed",
            );
        }
        let named = "Codex app-server named in RELAY_CODEX_CLIENTS answers with the relay account";
        if which("codex") {
            let mut cmd = command(
                "codex",
                &["exec", "--skip-git-repo-check", "--ephemeral", "Say hello"],
                &app_env("codex", &[]),
            );
            cmd.current_dir(&tmp.0);
            let out = run(cmd, 120);
            self.check(
                "codex exec answers with the relay account",
                out.stdout.contains("RELAY_OK"),
                out.tail(),
            );
            let answer = app_server_turn(&app_env("codex", &[]), "T3 Code", &tmp.0);
            self.check(
                named,
                answer.contains("turn/completed") && answer.contains("RELAY_OK"),
                &answer[answer.len().saturating_sub(600)..],
            );
            let answer = app_server_turn(&app_env("codex", &[]), "Other App", &tmp.0);
            self.check(
                "Codex app-server with a name the gateway does not know gets no answer",
                !answer.contains("RELAY_OK") && answer.contains("only serves the Codex client"),
                &answer[answer.len().saturating_sub(600)..],
            );
        } else {
            self.check(named, false, "codex not installed");
        }
        let (code, v, tail) = check(&["account", "check", "--client-name", "T3 Code", "--json"]);
        self.check(
            "account check passes for both agents and a named Codex app",
            code == 0
                && v["ok"] == true
                && [
                    "joined",
                    "proxy",
                    "gateway",
                    "client:claude",
                    "client:codex",
                ]
                .iter()
                .all(|id| {
                    v["checks"]
                        .to_string()
                        .contains(&format!("\"id\":\"{id}\""))
                }),
            (code, tail),
        );
        let (code, v, tail) = check(&[
            "account",
            "check",
            "codex",
            "--client-name",
            "Other App",
            "--json",
        ]);
        self.check(
            "account check names the line for the admin when the gateway refuses an app (exit 6)",
            code == 6
                && v["failed"] == "client:codex"
                && v["admin_line"] == "RELAY_CODEX_CLIENTS=Other App",
            (code, tail),
        );
        let body = json!({"model": "gpt-6.1-sol", "stream": true, "input": []});
        self.check(
            "a Codex app not named in RELAY_CODEX_CLIENTS is refused",
            signed(
                device,
                "/v1/responses",
                Body::Json(&body),
                &[
                    ("originator", "Other App"),
                    ("User-Agent", "Other App/0.170.0"),
                ],
            )
            .status
                == 403,
            (),
        );
        self.procs.stop(serve);
        let again = self
            .procs
            .spawn(self.relay_cmd(&["serve", "--port", &port], cenv), None);
        wait_for(15.0, || {
            matches!(get(SERVE, "/v1/whoami", &[]).status, 200 | 401)
        });
        self.check(
            "serve keeps the same key after a restart",
            read_json(&settings)["local_key"] == key.as_str(),
            (),
        );
        self.procs.stop(again);
    }

    /// A second gateway with two donors: one whose login the provider rejects, and one with
    /// a single slot. The consumer must get its answer from the good donor, and a donor whose
    /// only slot is busy must stay online.
    fn pool_checks(&self) {
        let tmp = &self.tmp;
        // Good, Stale and a person's sharing computer.
        self.start_gateway(POOL, "data2", &[("RELAY_MAX_DONORS", s(3))], "gateway2.log");
        if !wait_for(15.0, || get(POOL, "/health", &[]).status == 200) {
            self.check("second gateway starts", false, ());
            return;
        }
        let cookie = login(POOL);
        let upstream = format!("http://127.0.0.1:{UP}");
        let mut homes = std::collections::HashMap::new();
        for (name, login, slots) in [
            ("Good", "good-donor-login-0123456789", "1"),
            ("Stale", "expired-donor-login-0123456789", "2"),
        ] {
            let home = tmp.join(format!("pool-{name}"));
            write(
                home.join(".codex/auth.json"),
                json!({"tokens": {"access_token": login}}).to_string(),
            );
            let denv = with(
                &self.env,
                &[
                    ("HOME", s(home.display())),
                    ("CODEX_HOME", s(home.join(".codex").display())),
                    ("CLAUDE_CONFIG_DIR", s(home.join(".claude").display())),
                    ("AGENT_RELAY_CODEX_UPSTREAM", upstream.clone()),
                    ("RELAY_APP_HOME", s(home.join(".relay").display())),
                ],
            );
            let (_, inv) = self.invite(
                POOL,
                &cookie,
                json!({"name": name, "shares": {"codex": {"5h": 50, "week": 50}}}),
            );
            let out = self.join(
                inv["link"].as_str().unwrap_or(""),
                &denv,
                &home.join(".relay"),
            );
            self.check(
                &format!("pool donor {name} joins with an invite"),
                out.ok(),
                out.tail(),
            );
            let panel = s(PANEL);
            let mut args = vec!["share", "--slots", slots];
            if name == "Good" {
                args.extend(["--panel-port", &panel]);
            } else {
                args.push("--no-panel");
            }
            self.procs
                .spawn(self.relay_cmd(&args, &denv), Some(&home.join("donor.log")));
            homes.insert(name, home);
        }
        let donors = || {
            let state = self.state(POOL, &cookie);
            state["donors"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|d| (s(d["name"].as_str().unwrap_or("")), d))
                .collect::<std::collections::HashMap<String, Value>>()
        };
        let donor = |name: &str| donors().get(name).cloned().unwrap_or_default();
        self.check(
            "both pool donors come online",
            wait_for(15.0, || {
                let d = donors();
                d.len() == 2 && d.values().all(|d| d["state"] == "ready")
            }),
            donors(),
        );
        self.check(
            "donors report their slots",
            donor("Good")["slots"] == 1 && donor("Stale")["slots"] == 2,
            donors(),
        );

        // The pool's consumer: a device that only uses.
        let (_, inv) = self.invite(POOL, &cookie, json!({"name": "Pool", "uses": true}));
        let pool_home = tmp.join("pool-consumer");
        let penv = with(&self.env, &[("HOME", s(pool_home.display()))]);
        let out = self.join(
            inv["link"].as_str().unwrap_or(""),
            &penv,
            &pool_home.join(".relay"),
        );
        self.check("the pool's consumer device joins", out.ok(), out.tail());
        let device = self.device(&pool_home.join(".relay"), POOL_DEVICE, &penv, "pool.log");
        let ask = |session: &str, test: Option<&str>| responses(&device, session, test, none());
        let authorization = |s: &Value| s["authorization"].as_str().unwrap_or("").to_string();

        let tried = self.up.count();
        let answers: Vec<Resp> = (0..4).map(|n| ask(&format!("pool-{n}"), None)).collect();
        let stale_hits = self
            .seen_since(tried)
            .iter()
            .filter(|s| authorization(s).contains("expired"))
            .count();
        self.check(
            "a rejected donor login fails over and the consumer gets a 200",
            stale_hits > 0
                && answers
                    .iter()
                    .all(|a| a.status == 200 && a.text().contains("RELAY_OK")),
            answers.iter().map(|a| a.status).collect::<Vec<_>>(),
        );
        self.check(
            "the rejected login shows as login_rejected",
            wait_for(15.0, || {
                donor("Stale")["providers"]["codex"]["state"] == "login_rejected"
            }),
            donor("Stale"),
        );
        let tried = self.up.count();
        let more: Vec<u16> = (0..3)
            .map(|n| ask(&format!("pool-more-{n}"), None).status)
            .collect();
        self.check(
            "a rejected login gets no more requests",
            more == [200; 3]
                && !self
                    .seen_since(tried)
                    .iter()
                    .any(|s| authorization(s).contains("expired")),
            &more,
        );

        // The good donor has one slot. A second request of the same session waits for it,
        // longer than the gateway once waited before calling a donor that does not poll offline.
        let (slow, next, states) = std::thread::scope(|scope| {
            let first = scope.spawn(|| ask("pool-busy", Some("slow")).status);
            wait_for(15.0, || donor("Good")["active_jobs"] == 1);
            let second = scope.spawn(|| ask("pool-busy", None).status);
            let mut states = std::collections::BTreeSet::new();
            while !first.is_finished() || !second.is_finished() {
                states.insert(s(donor("Good")["state"].as_str().unwrap_or("")));
                std::thread::sleep(Duration::from_secs(1));
            }
            (
                first.join().unwrap_or(0),
                second.join().unwrap_or(0),
                states,
            )
        });
        let recent = self.state(POOL, &cookie)["recent"].clone();
        let no_capacity = recent
            .as_array()
            .is_some_and(|r| r.iter().any(|e| e["reason"] == "No donor capacity"));
        self.check(
            "a full donor is not marked offline and the waiting request is served",
            !states.contains("offline") && slow == 200 && next == 200 && !no_capacity,
            (&states, slow, next),
        );

        write(
            homes["Stale"].join(".codex/auth.json"),
            json!({"tokens": {"access_token": "renewed-donor-login-0123"}}).to_string(),
        );
        self.check(
            "a rejected donor comes back once its login changes",
            wait_for(30.0, || {
                donor("Stale")["providers"]["codex"]["state"] == "ok"
            }),
            donor("Stale"),
        );
        let log = read(tmp.join("gateway2.log"));
        self.check(
            "the pool gateway log has no logins",
            !log.contains("donor-login") && log.contains("\"failover\""),
            (),
        );
        self.owner_checks(&homes["Good"], &donor, &ask);
        self.person_checks(&cookie, &donor);
    }

    /// The owner of the "Good" donor uses the page on the device: pause, lower a limit, try
    /// to raise it past the admin's share, resume.
    fn owner_checks(
        &self,
        home: &Path,
        donor: &dyn Fn(&str) -> Value,
        ask: &dyn Fn(&str, Option<&str>) -> Resp,
    ) {
        let owner_file = home.join(".relay/owner.json");
        let key = s(read_json(&owner_file)["key"].as_str().unwrap_or(""));
        let page = |method: &str, path: &str, body: Value, host: Option<&str>| {
            let mut h = vec![("X-Owner-Key", key.as_str())];
            if let Some(host) = host {
                h.push(("Host", host));
            }
            call(PANEL, method, path, Body::Json(&body), &h)
        };
        self.check(
            "the owner page is served on the device",
            get(PANEL, "/", &[]).status == 200 && mode(&owner_file) == 0o600,
            (),
        );
        self.check(
            "the owner page API needs the key from the page's link",
            get(PANEL, "/api/state", &[]).status == 401
                && post(PANEL, "/api/owner", &json!({"paused": ["codex"]}), &[]).status == 401,
            (),
        );
        let evil = format!("evil.test:{PANEL}");
        self.check(
            "the owner page refuses other host names",
            page("GET", "/api/state", Value::Null, Some(&evil)).status == 403,
            (),
        );
        let codex = || donor("Good")["providers"]["codex"].clone();
        let r = page("POST", "/api/owner", json!({"paused": ["codex"]}), None);
        self.check(
            "pausing on the device reaches the gateway at once",
            r.status == 200
                && wait_for(3.0, || {
                    let d = donor("Good");
                    d["state"] == "paused" && d["paused_by"] == "owner"
                }),
            donor("Good"),
        );
        let tried = self.up.count();
        let answer = ask("owner-paused", None);
        let hits = self.seen_since(tried);
        self.check(
            "a paused donor gets no requests and another serves them",
            answer.status == 200
                && !hits.is_empty()
                && !hits.iter().any(|s| {
                    s["authorization"]
                        .as_str()
                        .unwrap_or("")
                        .contains("good-donor")
                }),
            answer.status,
        );
        page(
            "POST",
            "/api/owner",
            json!({"paused": [], "shares": {"codex": {"5h": 5}}}),
            None,
        );
        // The pool has used more than 5% of this window already, so the lower limit takes the
        // donor out.
        self.check(
            "the owner's lower limit becomes the donor's share",
            wait_for(3.0, || {
                let c = codex();
                c["donation"]["5h"]["share"] == 5.0
                    && c["donation"]["5h"]["admin_share"] == 50.0
                    && c["state"] == "exhausted"
            }),
            codex(),
        );
        page(
            "POST",
            "/api/owner",
            json!({"paused": [], "shares": {"codex": {"5h": 90, "week": 100}}}),
            None,
        );
        self.check(
            "the owner cannot raise a share past the admin's",
            wait_for(3.0, || {
                let c = codex();
                c["donation"]["5h"]["owner_share"] == 90.0
                    && c["donation"]["5h"]["share"] == 50.0
                    && c["donation"]["week"]["share"] == 50.0
                    && c["state"] == "ok"
            }),
            codex(),
        );
        let state = page("GET", "/api/state", Value::Null, None).json();
        self.check(
            "the owner page shows the gateway's view and recent requests",
            !state["view"].is_null()
                && state["view"]["providers"]["codex"]["donation"]["5h"]["admin_share"] == 50.0
                && state["history"].as_array().is_some_and(|h| {
                    h.iter()
                        .any(|h| h["provider"] == "codex" && h["status"] == 200)
                }),
            &state["history"],
        );
    }

    /// The admin adds a person with two computers, one that shares and one that uses, each
    /// with its own invite. The invite page shows the invite until it is used. The person's
    /// requests are served by someone else's donor, never by their own computer.
    fn person_checks(&self, cookie: &str, donor: &dyn Fn(&str) -> Value) {
        let tmp = &self.tmp;
        let (_, desk) = self.invite(
            POOL,
            cookie,
            json!({"person": "Riya", "name": "Riya desk",
                   "shares": {"codex": {"5h": 50, "week": 50}}}),
        );
        let (_, laptop) = self.invite(
            POOL,
            cookie,
            json!({"person": "Riya", "name": "Riya laptop", "uses": true}),
        );
        let laptop_link = s(laptop["link"].as_str().unwrap_or(""));
        let token = s(laptop_link.split_once('#').map_or("", |(_, t)| t));
        let page = get(POOL, "/join", &[]);
        self.check(
            "the invite page is served without a login",
            page.status == 200 && page.text().contains("Open in Agent Relay"),
            page.status,
        );
        let r = post(POOL, "/v2/invite", &json!({"invite": token}), &[]);
        let info = r.json();
        self.check(
            "the invite page learns who the invite is for",
            r.status == 200
                && info["state"] == "ok"
                && info["person"] == "Riya"
                && info["uses"] == true
                && info.get("token").is_none(),
            &info,
        );
        let home = tmp.join("person-desk");
        write(
            home.join(".codex/auth.json"),
            json!({"tokens": {"access_token": "riya-own-login-0123456789"}}).to_string(),
        );
        let denv = with(
            &self.env,
            &[
                ("HOME", s(home.display())),
                ("CODEX_HOME", s(home.join(".codex").display())),
                ("CLAUDE_CONFIG_DIR", s(home.join(".claude").display())),
                (
                    "AGENT_RELAY_CODEX_UPSTREAM",
                    format!("http://127.0.0.1:{UP}"),
                ),
                ("RELAY_APP_HOME", s(home.join(".relay").display())),
            ],
        );
        let out = self.join(
            desk["link"].as_str().unwrap_or(""),
            &denv,
            &home.join(".relay"),
        );
        self.check("the person's sharing computer joins", out.ok(), out.tail());
        self.procs.spawn(
            self.relay_cmd(&["share", "--no-panel"], &denv),
            Some(&home.join("donor.log")),
        );
        self.check(
            "it comes online as a donor",
            wait_for(15.0, || donor("Riya desk")["state"] == "ready"),
            donor("Riya desk"),
        );
        let laptop_home = tmp.join("person-laptop");
        let lenv = self.env.clone();
        let out = self.join(&laptop_link, &lenv, &laptop_home);
        self.check("the person's other computer joins", out.ok(), out.tail());
        let r = post(POOL, "/v2/invite", &json!({"invite": token}), &[]);
        self.check(
            "a used invite shows as used on the invite page",
            r.json()["state"] == "used",
            r.text(),
        );
        let device = self.device(&laptop_home, RIYA_LAPTOP, &lenv, "riya.log");
        let tried = self.up.count();
        let answers: Vec<u16> = (0..4)
            .map(|n| responses(&device, &format!("riya-{n}"), None, none()).status)
            .collect();
        let hits: Vec<String> = self
            .seen_since(tried)
            .iter()
            .map(|h| s(h["authorization"].as_str().unwrap_or("")))
            .collect();
        // The person's own donor is online and shares Codex, so only the routing rule keeps it out.
        self.check(
            "the person's requests are served by another donor, never their own",
            donor("Riya desk")["state"] == "ready"
                && answers == [200; 4]
                && !hits.is_empty()
                && !hits.iter().any(|h| h.contains("riya-own")),
            (&answers, &hits),
        );
        let usage = || {
            let state = self.state(POOL, cookie);
            let riya: Vec<Value> = state["v2"]["devices"]
                .as_array()
                .map(|d| {
                    d.iter()
                        .filter(|d| d["person"] == "Riya")
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let consumer_id = riya
                .iter()
                .find(|d| d["id"] == device.id.as_str())
                .map(|d| s(d["consumer_id"].as_str().unwrap_or("")))
                .unwrap_or_default();
            let used = state["v2"]["usage"][consumer_id.as_str()]["hour"].clone();
            (state, riya, used)
        };
        // Counted when each request ends, just after its last byte reached the consumer.
        wait_for(5.0, || usage().2["requests"].as_i64().unwrap_or(0) >= 4);
        let (state, riya, used) = usage();
        self.check(
            "the People view has both computers and the person's usage",
            riya.len() == 2
                && used["requests"].as_i64().unwrap_or(0) >= 4
                && used["output_tokens"].as_i64().unwrap_or(0) > 0,
            (&riya, &used),
        );
        let seen: Vec<Value> = state["v2"]["models"]["codex"]
            .as_array()
            .map(|m| m.iter().map(|m| m["model"].clone()).collect())
            .unwrap_or_default();
        self.check(
            "the models seen are listed per agent",
            seen.contains(&json!("gpt-6.1-sol")),
            &seen,
        );
    }
}

/// One turn of `codex app-server`, driven the way apps such as T3 Code drive it. Returns the
/// last message (the turn's end or an error), as text.
fn app_server_turn(env: &[(String, String)], client_name: &str, cwd: &Path) -> String {
    let mut cmd = command(
        "codex",
        &["app-server", "-c", "sandbox_mode=\"danger-full-access\""],
        env,
    );
    cmd.current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return String::new();
    };
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = std::sync::mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str(&line) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    let end = Instant::now() + Duration::from_secs(90);
    let mut send = |m: Value| {
        let _ = writeln!(stdin, "{m}");
        let _ = stdin.flush();
    };
    let until = |test: &dyn Fn(&Value) -> bool| -> Value {
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(m) if test(&m) => return m,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        Value::Null
    };
    send(json!({"id": 1, "method": "initialize",
                "params": {"clientInfo": {"name": client_name, "version": "1"}}}));
    until(&|m| m["id"] == 1);
    send(json!({"method": "initialized"}));
    send(json!({"id": 2, "method": "thread/start", "params": {"cwd": cwd.display().to_string()}}));
    let thread = until(&|m| m["id"] == 2)["result"]["thread"]["id"].clone();
    send(json!({"id": 3, "method": "turn/start",
                "params": {"threadId": thread, "input": [{"type": "text", "text": "Say hello"}]}}));
    let done = until(&|m| m["method"] == "turn/completed" || m["method"] == "error");
    let _ = child.kill();
    let _ = child.wait();
    done.to_string()
}

fn e2e_fixture(upstream: u16) -> E2e {
    let (gateway, relay) = binaries();
    let tmp = Scratch::new("relay-e2e-");
    let up = Upstream::start(upstream).expect("the stand-in providers' port is free");
    let env = clean_env(&tmp.0);
    E2e {
        procs: Procs::default(),
        tmp,
        c: Checks::default(),
        gateway,
        relay,
        up,
        env,
    }
}

#[test]
fn multi_codex_accounts_end_to_end() {
    let upstream = UP + 2;
    let t = e2e_fixture(upstream);
    t.multi_account(upstream);
}

#[test]
fn end_to_end() {
    let t = e2e_fixture(UP);
    t.main();
    let E2e { procs, tmp, c, .. } = t;
    // Every child stops before the folder goes, so none writes into it as it is removed.
    drop(procs);
    drop(tmp);
    c.finish();
}

#[test]
fn antigravity_routes_streams_and_grounded_search_with_donor_quota() {
    use std::sync::{Arc, Mutex};

    let (gateway, relay) = binaries();
    let tmp = Scratch::new("relay-antigravity-");
    let procs = Procs::default();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let upstream = relay_tests::http::serve("127.0.0.1", 0, Arc::new(move |req, out| {
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        if req.header("authorization") != Some("Bearer fixture-antigravity-login")
            || req.header("x-goog-user-project").is_some()
        {
            out.json(403, &[], &json!({}));
            return;
        }
        if req.path() != "/v1internal:loadCodeAssist" && body["project"] != "fixture-project" {
            out.json(400, &[], &json!({}));
            return;
        }
        match req.target.as_str() {
            "/v1internal:loadCodeAssist" => out.json(200, &[], &json!({"cloudaicompanionProject":"fixture-project"})),
            "/v1internal:fetchAvailableModels" => out.json(200, &[], &json!({"models":{
                "gemini-4-neon-low":{}, "gemini-4-carbon-high":{}, "gemini-3.5-flash-lite":{}, "claude-opus-5-5":{}
            }})),
            "/v1internal:retrieveUserQuotaSummary" => out.json(200, &[], &json!({"groups":[
                {"displayName":"Gemini Models","buckets":[
                    {"bucketId":"gemini-5h","displayName":"Five hour","window":"5h","remainingFraction":0.6},
                    {"bucketId":"gemini-weekly","displayName":"Weekly","window":"weekly","remainingFraction":0.8}
                ]},
                {"displayName":"Third party","buckets":[
                    {"bucketId":"third-party","displayName":"Weekly","window":"weekly","remainingFraction":0}
                ]}
            ]})),
            "/v1internal:streamGenerateContent?alt=sse" => {
                seen.lock().unwrap().push(body.clone());
                if body["request"]["generationConfig"]["thinkingConfig"]["thinkingLevel"] != "LOW" || body["model"] != "gemini-4-neon-low" || body["requestType"] != "agent"
                    || body["request"].get("model").is_some()
                {
                    out.json(400, &[], &json!({}));
                    return;
                }
                let reply = json!({"response":{
                    "candidates":[{"content":{"parts":[{"functionCall":{"name":"read_file","args":{"path":"synthetic.txt"}},"thoughtSignature":"fixture-signature"}]},"finishReason":"STOP"}],
                    "usageMetadata":{"promptTokenCount":10,"cachedContentTokenCount":3,"candidatesTokenCount":6,"thoughtsTokenCount":2}
                }});
                out.send(200, &[("Content-Type","text/event-stream")], format!("data: {reply}\r\n\r\n").as_bytes());
            }
            "/v1internal:generateContent" if body["requestType"] == "web_search" && body["model"] == "gemini-3.5-flash-lite" => {
                seen.lock().unwrap().push(body);
                out.json(200, &[], &json!({"response":{
                    "candidates":[{"groundingMetadata":{"groundingChunks":[{"web":{"title":"Fixture","uri":"https://example.test/"}}]}}],
                    "usageMetadata":{"promptTokenCount":4,"candidatesTokenCount":2}
                }}));
            }
            _ => out.json(404, &[], &json!({})),
        }
    })).unwrap();
    let gw = GW + 3;
    let proxy_port = GW + 46;
    let env = clean_env(&tmp.0);
    let genv = with(
        &env,
        &[
            ("RELAY_ADMIN_TOKEN", ADMIN.into()),
            ("RELAY_MAX_EFFORT", "medium".into()),
            ("RELAY_PORT", gw.to_string()),
            ("RELAY_DATA", s(tmp.join("data").display())),
            ("RELAY_PUBLIC_URL", format!("http://127.0.0.1:{gw}")),
        ],
    );
    procs.spawn(
        command(&gateway, &[], &genv),
        Some(&tmp.join("gateway.log")),
    );
    assert!(wait_for(10.0, || get(gw, "/health", &[]).status == 200));
    let cookie = login(gw);
    let headers = [("Cookie", cookie.as_str())];
    let join = |home: &Path, name: &str, owner: &str, shares: Value, uses: bool| {
        let r = post(
            gw,
            "/api/invites",
            &json!({"name":name,"person":owner,"shares":shares,"uses":uses}),
            &headers,
        );
        assert_eq!(r.status, 201, "{}", r.text());
        let invite = r.json();
        let env = with(
            &env,
            &[
                ("HOME", s(home.display())),
                ("RELAY_APP_HOME", s(home.join("relay").display())),
            ],
        );
        let result = run(
            command(&relay, &["join", invite["link"].as_str().unwrap()], &env),
            20,
        );
        assert!(result.ok(), "{}", result.tail());
        env
    };
    let donor_home = tmp.join("donor");
    write(donor_home.join(".gemini/antigravity-cli/antigravity-oauth-token"), json!({
        "auth_method":"consumer", "token":{"access_token":"fixture-antigravity-login","expiry":"2099-01-01T00:00:00Z"},
        "id_token_email":"agd@example.test"
    }).to_string());
    let donor = join(
        &donor_home,
        "agd-donor",
        "Share",
        json!({"antigravity":{"5h":40,"week":40}}),
        false,
    );
    let donor = with(
        &donor,
        &[(
            "AGENT_RELAY_ANTIGRAVITY_UPSTREAM",
            format!("http://127.0.0.1:{upstream}"),
        )],
    );
    procs.spawn(
        command(&relay, &["share", "--no-panel"], &donor),
        Some(&tmp.join("donor.log")),
    );
    let user_home = tmp.join("consumer");
    let user = join(&user_home, "agd-client", "Use", json!(null), true);
    let port = proxy_port.to_string();
    procs.spawn(
        command(&relay, &["serve", "--port", &port], &user),
        Some(&tmp.join("serve.log")),
    );
    let keyfile = user_home.join("relay/local.json");
    assert!(wait_for(10.0, || keyfile.exists()));
    let key = format!(
        "Bearer {}",
        read_json(&keyfile)["local_key"].as_str().unwrap()
    );
    let auth = [
        ("Authorization", key.as_str()),
        ("User-Agent", "antigravity/cli/1.5.21"),
    ];
    let state = || get(gw, "/api/state", &headers).json();
    assert!(
        wait_for(12.0, || {
            state()["donors"].as_array().is_some_and(|d| {
                d.iter().any(|d| {
                    d["providers"]["antigravity"]["state"] == "ok"
                        && d["providers"]["antigravity"]["donation"]["5h"]["reported_pct"] == 40.0
                })
            })
        }),
        "{}",
        state()
    );

    let turn = json!({
        "contents":[{"role":"user","parts":[{"text":"Read the synthetic file"}]}],
        "generationConfig":{"thinkingConfig":{"thinkingLevel":"HIGH"}},
        "labels":{"root_cascade_id":"fixture-root","cascade_id":"fixture-tool"},
        "tools":[{"functionDeclarations":[{"name":"read_file"}]}]
    });
    let streaming = "/antigravity/v1beta/models/gemini-4-neon:streamGenerateContent?alt=sse";
    let r = post(proxy_port, streaming, &turn, &auth);
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains("fixture-signature") && r.text().contains("read_file"));
    assert!(!r.text().contains("\"response\":"));
    let r = post(
        proxy_port,
        "/antigravity/v1beta/models/gemini-3.5-flash-lite:generateContent",
        &json!({"contents":[{"role":"user","parts":[{"text":"Find a synthetic reference"}]}],"tools":[{"googleSearch":{}}]}),
        &auth,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        r.json()["candidates"][0]["groundingMetadata"]["groundingChunks"][0]["web"]["uri"],
        "https://example.test/"
    );
    assert_eq!(
        post(
            proxy_port,
            streaming,
            &json!({"tools":[{"codeExecution":{}}]}),
            &auth
        )
        .status,
        400
    );
    assert_eq!(
        post(
            proxy_port,
            "/antigravity/v1beta/models/claude-opus-5-5:generateContent",
            &turn,
            &auth
        )
        .status,
        404
    );
    for body in [&turn, &json!({"contents":[]})] {
        let r = post(
            proxy_port,
            "/antigravity/v1beta/models/gemini-4-carbon:streamGenerateContent?alt=sse",
            body,
            &auth,
        );
        assert_eq!(
            r.status, 404,
            "a high-only catalog cannot serve a medium ceiling"
        );
    }
    assert_eq!(requests.lock().unwrap().len(), 2);
    assert!(wait_for(5.0, || state()["totals"]["output_tokens"] == 10));
}
