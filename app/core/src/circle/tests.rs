//! Real loopback UDP, QUIC, HTTP and SSE, with no global environment changes.
use super::*;
use crate::proxy;
use axum::{
    body::Body,
    extract::Request,
    response::{IntoResponse, Response},
};
use http_body_util::BodyExt;
use request::{Head, Reply};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use tokio::task::JoinSet;
use tokio::time::sleep;
use upstream::net;

mod governance;
mod reliability;

#[derive(Default)]
struct ProviderState {
    /// Answer with this status instead, at once or after `release`.
    fail: AtomicUsize,
    gate_fail: AtomicBool,
    bench: AtomicBool,
    count: AtomicUsize,
    active: AtomicUsize,
    release: tokio::sync::Notify,
}
struct Call(Arc<ProviderState>);
impl Drop for Call {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, SeqCst);
    }
}

async fn upstream(state: Arc<ProviderState>, req: Request) -> Response {
    let path = req.uri().path().to_owned();
    let auth = req.headers()["authorization"].to_str().unwrap().to_owned();
    let donor = auth
        .strip_prefix("Bearer standin-")
        .unwrap()
        .parse::<usize>()
        .unwrap();
    if path.ends_with("fetchAvailableModels") {
        return json!({"models":{"gemini-3-flash":{}}})
            .to_string()
            .into_response();
    }
    if path.ends_with("retrieveUserQuotaSummary") {
        return json!({"buckets":[{"bucketId":"gemini-5h","displayName":"short","remainingFraction":1.0},{"bucketId":"gemini-weekly","displayName":"week","remainingFraction":1.0}]}).to_string().into_response();
    }
    let fail = state.fail.load(SeqCst);
    if fail != 0 {
        state.count.fetch_add(1, SeqCst);
        if state.gate_fail.load(SeqCst) {
            state.active.fetch_add(1, SeqCst);
            state.release.notified().await;
        }
        let status = axum::http::StatusCode::from_u16(fail as u16).unwrap();
        return (status, "{}").into_response();
    }
    if path.ends_with("count_tokens") {
        return (
            [("content-type", "application/json")],
            r#"{"input_tokens":12}"#,
        )
            .into_response();
    }
    let bytes = axum::body::to_bytes(req.into_body(), 1 << 20)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    // Each answer ends with its provider's terminal event, or the donor aborts it as truncated.
    let (tag, end) = match path.as_str() {
        "/responses" => {
            assert_eq!(body["store"], false);
            assert!(body.get("service_tier").is_none());
            (
                &body["input"][0]["content"],
                format!(
                    "data: {}\n\n",
                    json!({"type":"response.completed","response":{"usage":{"input_tokens":12,"output_tokens":5}}})
                ),
            )
        }
        "/v1/messages" => (
            &body["messages"][0]["content"],
            format!(
                "data: {}\n\ndata: {}\n\n",
                json!({"type":"message_delta","usage":{"input_tokens":12,"output_tokens":5}}),
                json!({"type":"message_stop"})
            ),
        ),
        "/v1internal:streamGenerateContent" => (
            &body["request"]["contents"][0]["parts"][0]["text"],
            format!(
                "data: {}\n\n",
                json!({"response":{"candidates":[{"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":5}}})
            ),
        ),
        _ => panic!("wrong provider path"),
    };
    state.count.fetch_add(1, SeqCst);
    if state.bench.swap(false, SeqCst) {
        return axum::http::StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let first = json!({"tag":tag,"donor":donor});
    let first = if path.starts_with("/v1internal") {
        json!({"response":first})
    } else {
        first
    };
    state.active.fetch_add(1, SeqCst);
    let guard = Call(state);
    // No tail until the test has observed the concurrent first chunks.
    let hold_eof = tag.as_str() == Some("hold-eof");
    let gated = tag
        .as_str()
        .is_some_and(|t| t.starts_with("private-") || t.starts_with("race-") || t == "hold");
    let data = futures_util::stream::unfold(
        (0, guard, first, end),
        move |(i, guard, first, end)| async move {
            if i == 2 {
                if hold_eof {
                    guard.0.release.notified().await;
                }
                return None;
            }
            if i == 1 && gated {
                guard.0.release.notified().await;
            }
            let msg = if i == 0 {
                format!("data: {first}\n\n")
            } else {
                end.clone()
            };
            Some((Ok::<_, std::io::Error>(msg), (i + 1, guard, first, end)))
        },
    );
    let mut res = Response::builder();
    if !hold_eof {
        res = res.header("content-type", "text/event-stream");
    }
    res.body(Body::from_stream(data)).unwrap()
}

async fn node(
    paths: Paths,
    n: usize,
    tasks: &mut JoinSet<()>,
    state: Arc<ProviderState>,
) -> Arc<Node> {
    let init = Init {
        name: "Friday".into(),
        circle: Some("test-circle".into()),
        ..Default::default()
    };
    node_in(paths, init, n, tasks, state).await
}

async fn node_in(
    paths: Paths,
    init: Init,
    n: usize,
    tasks: &mut JoinSet<()>,
    state: Arc<ProviderState>,
) -> Arc<Node> {
    let l = proxy::bind(0).await.unwrap();
    let target = net::Target::parse(&format!("http://{}", l.local_addr().unwrap())).unwrap();
    tasks.spawn(async move {
        axum::serve(
            l,
            axum::Router::new().fallback(move |req| upstream(state.clone(), req)),
        )
        .await
        .unwrap();
    });
    let home = paths.home.clone();
    let logins = Logins {
        codex_home: home.clone(),
        claude_dir: home.clone(),
        antigravity_dir: home.clone(),
        claude_json: home.join("settings"),
        items: None,
    };
    let token = format!("standin-{n}");
    for (p, data) in [
        (Provider::Codex, json!({"tokens":{"access_token":token}})),
        (
            Provider::Claude,
            json!({"claudeAiOauth":{"accessToken":token}}),
        ),
        (
            Provider::Antigravity,
            json!({"token":{"access_token":token,"expiry":"2099-01-01T00:00:00Z"},"auth_method":"consumer","project_id":"mock"}),
        ),
    ] {
        config::write_json(&logins.file(p), &data).unwrap();
    }
    let mut node = Node::open_in(&paths, &paths, Some(init), logins, true)
        .await
        .unwrap();
    Arc::get_mut(&mut Arc::get_mut(&mut node).unwrap().donor)
        .unwrap()
        .use_standin(target);
    node.action(&json!({"op":"limits","providers":Provider::ALL,"limits":{"slots":4,"five_hours":2_000_000,"week":4_000_000}})).await.unwrap();
    tasks.spawn(node.clone().run());
    tasks.spawn(crate::antigravity::watch(node.donor.clone()));
    node
}

async fn approve(a: &Node, b: &Node, share: bool, receive: bool) {
    let id = b.endpoint.id();
    let phrase = a.lock().record.peers[&id].phrase.clone();
    assert_eq!(phrase, b.lock().record.peers[&a.endpoint.id()].phrase);
    assert_eq!(phrase.split_whitespace().count(), 4);
    a.action(&json!({"op":"approve","id":id,"phrase":phrase,"may_consume":share,"may_receive_prompts":receive})).await.unwrap();
}
async fn pair(a: &Node, b: &Node) {
    let code = a.invite().await.unwrap();
    b.join(&code).await.unwrap();
    assert!(!a.lock().record.peers[&b.endpoint.id()].approved);
    assert!(!b.lock().record.peers[&a.endpoint.id()].may_receive_prompts);
    approve(a, b, false, true).await;
    approve(b, a, true, false).await;
}

async fn wait(mut ready: impl FnMut() -> bool) {
    timeout(Duration::from_secs(15), async {
        while !ready() {
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("condition timed out");
}
fn ready(a: &Node, b: &Node) -> bool {
    a.lock()
        .runtime
        .live
        .get(&b.endpoint.id())
        .is_some_and(|l| l.offers.len() == 3 && l.remote_approved)
}
fn request(p: Provider, tag: &str) -> Request {
    let (path, agent, body) = match p {
        Provider::Codex => (
            "/v1/responses",
            "codex_exec/1",
            json!({"model":"gpt-5","stream":true,"store":true,"service_tier":"priority","input":[{"role":"user","content":tag}]}),
        ),
        Provider::Claude => (
            "/anthropic/v1/messages",
            "claude-cli/1",
            json!({"model":"claude-sonnet-4","stream":true,"max_tokens":32,"messages":[{"role":"user","content":tag}]}),
        ),
        Provider::Antigravity => (
            "/antigravity/v1beta/models/gemini-3-flash:streamGenerateContent?alt=sse",
            "antigravity/cli/1",
            json!({"contents":[{"role":"user","parts":[{"text":tag}]}]}),
        ),
    };
    Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", "Bearer local")
        .header("user-agent", agent)
        .header("originator", "codex_exec")
        .header("x-app", "cli")
        .header("session-id", "sticky")
        .body(Body::from(body.to_string()))
        .unwrap()
}
async fn begin(a: &Arc<Node>, p: Provider, tag: &str) -> (usize, Body) {
    let resp = proxy::circle("local", a, request(p, tag)).await;
    assert_eq!(resp.status(), 200, "{tag}");
    assert_eq!(resp.headers()["content-type"], "text/event-stream");
    let mut stream = resp.into_body();
    let data = timeout(Duration::from_secs(3), stream.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    let value: Value = serde_json::from_slice(&data[6..]).unwrap();
    assert_eq!(value["tag"], tag);
    (value["donor"].as_u64().unwrap() as usize, stream)
}
async fn finish(stream: Body) {
    let tail = axum::body::to_bytes(stream, 4096).await.unwrap();
    assert!(String::from_utf8_lossy(&tail).contains("usage"));
}
async fn hostile(conn: &Connection, body: &[u8], len: usize) -> Reply {
    let (mut tx, mut rx) = conn.open_bi().await.unwrap();
    let head = Head {
        provider: Provider::Codex,
        path: "/responses".into(),
        headers: vec![
            ("originator".into(), "codex_exec".into()),
            ("user-agent".into(), "codex_exec/1".into()),
        ],
        len,
    };
    mesh::write(&mut tx, &head).await.unwrap();
    let r = mesh::read(&mut rx).await.unwrap();
    if r != Reply::Upload {
        return r;
    }
    tx.write_all(body).await.unwrap();
    tx.finish().unwrap();
    mesh::read(&mut rx).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ten_peers() {
    let tmp = tempfile::tempdir().unwrap();
    let mut tasks = JoinSet::new();
    let mut nodes = vec![];
    let mut states = vec![];
    for i in 0..10 {
        let state = Arc::new(ProviderState::default());
        nodes.push(
            node(
                Paths {
                    home: tmp.path().join(i.to_string()),
                },
                i,
                &mut tasks,
                state.clone(),
            )
            .await,
        );
        states.push(state);
    }
    let n = &nodes;
    let first = n[0].invite().await.unwrap();
    assert!(control::Invite::decode(&first.replace("circle1_", "circle1_A")).is_err());
    n[1].join(&first).await.unwrap();
    assert!(n[2].join(&first).await.is_err());
    approve(&n[0], &n[1], false, true).await;
    approve(&n[1], &n[0], true, false).await;
    for i in 1..10 {
        pair(&n[i], &n[(i + 1) % 10]).await;
    }
    wait(|| (0..10).all(|i| ready(&n[i], &n[(i + 1) % 10]))).await;
    assert!(n.iter().all(|node| node.view()["peers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["status"] == "Ready · Direct")));
    let started = Instant::now();
    let results =
        futures_util::future::join_all((0..10).map(|i| async move {
            begin(&n[i], Provider::ALL[i % 3], &format!("private-{i}")).await
        }))
        .await;
    eprintln!(
        "10 concurrent streams, all first chunks in {:?}",
        started.elapsed()
    );
    for (i, (donor, _)) in results.iter().enumerate() {
        assert_eq!(*donor, (i + 1) % 10);
    }
    assert!(states.iter().all(|s| s.active.load(SeqCst) == 1));
    for state in &states {
        state.release.notify_one();
    }
    futures_util::future::join_all(results.into_iter().map(|(_, s)| finish(s))).await;
    for i in 0..10 {
        let donor = &n[(i + 1) % 10];
        assert_eq!(donor.lock().record.ledger.served(n[i].endpoint.id()), 17);
        assert_eq!(states[i].count.load(SeqCst), 1);
        let disk = std::fs::read_to_string(donor.donor.paths.home.join("circle.json")).unwrap();
        for secret in ["private-", "standin-", &first] {
            assert!(!disk.contains(secret));
        }
    }
    let conn = n[2].lock().runtime.live[&n[3].endpoint.id()].conn.clone();
    for body in [
        br#"{"model":"gpt-5","stream":true,"smuggle":1}"#.as_slice(),
        br#"{"model":"claude-3","stream":true}"#,
        br#"{"model":"gpt-5","stream":true,"stream":false}"#,
    ] {
        assert_eq!(hostile(&conn, body, body.len()).await, Reply::Refused(400));
    }
    assert_eq!(
        hostile(&conn, b"", 32 * 1024 * 1024 + 1).await,
        Reply::Refused(413)
    );
    let reverse = n[3].lock().runtime.live[&n[2].endpoint.id()].conn.clone();
    assert_eq!(hostile(&reverse, b"", 0).await, Reply::Refused(403));
    assert_eq!(states[3].count.load(SeqCst), 1);

    // Pin Codex on 0 and 3 before adding alternatives.
    for i in [9, 2] {
        let (d, s) = begin(&n[i], Provider::Codex, "pin").await;
        assert_eq!(d, (i + 1) % 10);
        finish(s).await;
    }
    for (a, b) in [(9, 2), (2, 4), (5, 3)] {
        pair(&n[a], &n[b]).await;
    }
    wait(|| ready(&n[9], &n[2]) && ready(&n[2], &n[4]) && ready(&n[5], &n[3])).await;
    let (d, s) = begin(&n[9], Provider::Codex, "sticky").await;
    assert_eq!(d, 0);
    finish(s).await;
    n[0].endpoint.close().await;
    n[1].endpoint.close().await;
    let (d, s) = begin(&n[9], Provider::Codex, "failover").await;
    assert_eq!(d, 2);
    finish(s).await;
    states[3].bench.store(true, SeqCst);
    let (d, s) = begin(&n[2], Provider::Codex, "limited").await;
    assert_eq!(d, 4);
    finish(s).await;
    assert!(n[3].lock().record.ledger.bench[&Provider::Codex] > now());

    // Isolate five-hour and weekly token cap checks. The winning upstream remains
    // blocked until both consumers have received their first SSE chunks.
    for (short, week) in [(10_000, 500_000), (10_000, 10_000)] {
        n[3].action(&json!({"op":"limits","providers":Provider::ALL,
            "limits":{"slots":0,"five_hours":short,"week":week}}))
            .await
            .unwrap();
        wait(|| {
            [2, 5].iter().all(|&i| {
                n[i].lock().runtime.live[&n[3].endpoint.id()]
                    .offers
                    .contains(&Provider::Claude)
            })
        })
        .await;
        let before = states[3].count.load(SeqCst);
        for i in [2, 5] {
            n[i].lock().runtime.routes.pin_for_test(n[3].endpoint.id());
        }
        let (one, two) = tokio::join!(
            begin(&n[2], Provider::Claude, "race-a"),
            begin(&n[5], Provider::Claude, "race-b")
        );
        assert_ne!(one.0 == 3, two.0 == 3);
        assert_eq!(states[3].count.load(SeqCst), before + 1);
        states[one.0].release.notify_one();
        states[two.0].release.notify_one();
        tokio::join!(finish(one.1), finish(two.1));
    }

    let (d, stream) = begin(&n[6], Provider::Codex, "hold").await;
    assert_eq!(d, 7);
    let revoked = n[6].endpoint.id();
    let old = n[6].lock().runtime.live[&n[7].endpoint.id()].conn.clone();
    n[7].action(&json!({"op":"revoke","id":revoked}))
        .await
        .unwrap();
    timeout(Duration::from_secs(2), old.closed()).await.unwrap();
    assert!(axum::body::to_bytes(stream, 4096).await.is_err());
    wait(|| states[7].active.load(SeqCst) == 0 && n[7].lock().runtime.active.is_empty()).await;
    assert!(!n[7].lock().record.peers.contains_key(&revoked));
    assert!(n[7].lock().record.ledger.served(revoked) > 128000);
    let fresh = n[6]
        .endpoint
        .connect(n[7].address().unwrap(), ALPN)
        .await
        .unwrap();
    let (mut tx, _rx) = fresh.open_bi().await.unwrap();
    mesh::write(&mut tx, &mesh::Hello::Connect).await.unwrap();
    assert!(timeout(Duration::from_secs(2), fresh.closed())
        .await
        .unwrap()
        .to_string()
        .contains("unauthorized"));
    let paths = n[7].donor.paths.clone();
    let logins = n[7].donor.logins.clone();
    assert!(Node::open_in(&paths, &paths, None, logins.clone(), true)
        .await
        .is_err());
    tasks.shutdown().await;
    drop(nodes);
    let restarted = Node::open_in(&paths, &paths, None, logins, true)
        .await
        .unwrap();
    assert!(!restarted.lock().record.peers.contains_key(&revoked));
    assert!(restarted.lock().record.ledger.served(revoked) > 128000);
}

#[tokio::test]
async fn codex_early_close_after_completed_settles_exact_usage() {
    let mut tasks = JoinSet::new();
    let donor_dir = tempfile::tempdir().unwrap();
    let consumer_dir = tempfile::tempdir().unwrap();
    let donor_state = Arc::new(ProviderState::default());
    let consumer_state = Arc::new(ProviderState::default());
    let donor = node(
        Paths {
            home: donor_dir.path().into(),
        },
        0,
        &mut tasks,
        donor_state.clone(),
    )
    .await;
    let consumer = node(
        Paths {
            home: consumer_dir.path().into(),
        },
        1,
        &mut tasks,
        consumer_state,
    )
    .await;
    pair(&consumer, &donor).await;
    donor
        .action(&json!({"op":"limits","providers":[Provider::Codex],"limits":{"slots":2,"five_hours":500_000,"week":2_000_000}}))
        .await
        .unwrap();
    wait(|| {
        consumer
            .lock()
            .runtime
            .live
            .get(&donor.endpoint.id())
            .is_some_and(|l| l.offers.contains(&Provider::Codex))
    })
    .await;

    let res = proxy::circle("local", &consumer, request(Provider::Codex, "hold-eof")).await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    let mut stream = res.into_body();
    let mut seen = String::new();
    while !seen.contains("response.completed") {
        let frame = timeout(Duration::from_secs(5), stream.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        seen.push_str(&String::from_utf8_lossy(frame.data_ref().unwrap()));
    }
    // Consumer closes immediately after response.completed, before upstream sends EOF.
    drop(stream);

    let consumer_id = consumer.endpoint.id();
    wait(|| donor.lock().record.ledger.served(consumer_id) == 17).await;
    assert_eq!(donor.lock().record.ledger.served(consumer_id), 17);
    donor_state.release.notify_one();
    tasks.shutdown().await;
}

#[tokio::test]
async fn multi_account_failover_and_realtime_activity_and_gateway_pause_isolation() {
    let mut tasks = JoinSet::new();
    let donor_dir = tempfile::tempdir().unwrap();
    let consumer_dir = tempfile::tempdir().unwrap();
    let primary_state = Arc::new(ProviderState::default());
    let backup_state = Arc::new(ProviderState::default());
    let consumer_state = Arc::new(ProviderState::default());

    let donor = node(
        Paths {
            home: donor_dir.path().into(),
        },
        0,
        &mut tasks,
        primary_state.clone(),
    )
    .await;
    let consumer = node(
        Paths {
            home: consumer_dir.path().into(),
        },
        1,
        &mut tasks,
        consumer_state,
    )
    .await;

    // Even if Gateway's owner.json pauses Codex, Circle must NOT block Codex offers!
    config::write_json(
        &donor_dir.path().join("owner.json"),
        &json!({"key":"test","paused":["codex"],"shares":{}}),
    )
    .unwrap();
    donor.donor.reload_owner();

    // Stand up a second Codex upstream & extra account folder on donor.
    let l2 = proxy::bind(0).await.unwrap();
    let target2 = net::Target::parse(&format!("http://{}", l2.local_addr().unwrap())).unwrap();
    let backup_clone = backup_state.clone();
    tasks.spawn(async move {
        axum::serve(
            l2,
            axum::Router::new().fallback(move |req| upstream(backup_clone.clone(), req)),
        )
        .await
        .unwrap();
    });
    let extra_dir = donor_dir.path().join("codex-backup");
    std::fs::create_dir_all(&extra_dir).unwrap();
    let extra_folder = crate::login_finder::Folder {
        provider: Provider::Codex,
        path: extra_dir.clone(),
        implicit_claude: false,
    };
    let extra_id = extra_folder.key();
    config::write_json(
        &extra_dir.join("auth.json"),
        &json!({"tokens":{"access_token":"standin-2"}}),
    )
    .unwrap();
    let mut extra_donor = Donor::new_account(
        Paths {
            home: donor_dir.path().into(),
        },
        String::new(),
        extra_folder.clone(),
        Settings {
            slots: 10,
            stop_at: 85.0,
        },
    )
    .unwrap();
    extra_donor.use_standin(target2);
    let extra_donor = Arc::new(extra_donor);
    {
        donor.extra_donors.lock().unwrap().insert(
            extra_id.clone(),
            ExtraAccount {
                donor: extra_donor.clone(),
                folder: extra_folder.clone(),
                _tasks: JoinSet::new(),
            },
        );
    }

    pair(&consumer, &donor).await;
    // Start with only Codex enabled, then enable primary + backup Codex via op="account".
    donor
        .action(&json!({"op":"limits","providers":[Provider::Codex],"limits":{"slots":4,"five_hours":2_000_000,"week":4_000_000}}))
        .await
        .unwrap();
    donor
        .action(&json!({
            "op": "account",
            "id": "codex",
            "provider": "codex",
            "enabled": true,
            "paused": false,
            "stop_at_5h": 90,
            "stop_at_week": 95,
        }))
        .await
        .unwrap();
    donor
        .action(&json!({
            "op": "account",
            "id": extra_id,
            "provider": "codex",
            "enabled": true,
            "paused": false,
            "stop_at_5h": 80,
            "stop_at_week": 85,
        }))
        .await
        .unwrap();
    wait(|| {
        let st = donor.lock();
        st.runtime.ready_accounts.iter().any(|id| id == "codex")
            && st.runtime.ready_accounts.iter().any(|id| id == &extra_id)
    })
    .await;
    wait(|| {
        consumer
            .lock()
            .runtime
            .live
            .get(&donor.endpoint.id())
            .is_some_and(|l| l.offers.contains(&Provider::Codex))
    })
    .await;

    // Force 429 on primary account -> Circle must automatically fail over to backup account (donor=2)!
    primary_state.bench.store(true, SeqCst);
    let res = proxy::circle("local", &consumer, request(Provider::Codex, "failover-ok")).await;
    assert_eq!(res.status(), 200);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        text.contains("\"donor\":2"),
        "expected failover to backup account: {text}"
    );

    // Verify realtime view reports:
    // - primary account benched after 429, backup account still sharing,
    // - per-friend 5h & weekly tokens + by_provider + my_offers,
    // - recent_activity with both the 429 on primary and ok on backup.
    let view = donor.view();
    let accounts = view["accounts"].as_array().unwrap();
    let primary_acct = accounts.iter().find(|a| a["id"] == "codex").unwrap();
    assert_eq!(primary_acct["state"], "benched");
    assert_eq!(primary_acct["stop_at_5h"], 90.0);
    assert_eq!(primary_acct["stop_at_week"], 95.0);
    assert!(primary_acct["reason"]
        .as_str()
        .unwrap_or("")
        .contains("429"));
    assert!(view["offering_providers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p == "codex"));

    let peer_view = &view["peers"].as_array().unwrap()[0];
    assert_eq!(peer_view["served_5h"], 17);
    assert_eq!(peer_view["served_week"], 17);
    assert_eq!(peer_view["served_requests_week"], 1);
    assert_eq!(peer_view["by_provider"]["codex"]["week"], 17);

    let activity = view["recent_activity"].as_array().unwrap();
    assert!(activity.len() >= 2);
    assert!(activity.iter().any(|e| e["status"] == "429"));
    assert!(activity
        .iter()
        .any(|e| e["status"] == "ok" && e["tokens"] == 17 && e["account_id"] == extra_id));

    // Pause backup account -> now no Codex accounts are offering, and my_offer_reason explains why!
    donor
        .action(&json!({
            "op": "account",
            "id": extra_id,
            "provider": "codex",
            "paused": true,
        }))
        .await
        .unwrap();
    let after_pause = donor.view();
    assert!(after_pause["offering_providers"]
        .as_array()
        .unwrap()
        .is_empty());
    let reason = after_pause["peers"][0]["my_offer_reason"]
        .as_str()
        .unwrap_or("");
    assert!(
        reason.contains("429") || reason.contains("Paused"),
        "expected diagnostic offer reason, got: {reason:?}"
    );

    // Reject invalid stop_at percentages.
    assert!(donor
        .action(&json!({"op":"account","id":"codex","provider":"codex","stop_at_week":120}))
        .await
        .is_err());

    // Re-enable backup Codex and turn off `may_receive_prompts` on consumer -> truthful 503 hint!
    donor
        .action(&json!({
            "op": "account",
            "id": extra_id,
            "provider": "codex",
            "paused": false,
        }))
        .await
        .unwrap();
    wait(|| {
        consumer
            .lock()
            .runtime
            .live
            .get(&donor.endpoint.id())
            .is_some_and(|l| l.offers.contains(&Provider::Codex))
    })
    .await;
    let donor_id = donor.endpoint.id();
    let phrase = consumer.lock().record.peers[&donor_id].phrase.clone();
    consumer
        .action(&json!({
            "op": "approve",
            "id": donor_id,
            "phrase": phrase,
            "may_consume": false,
            "may_receive_prompts": false,
        }))
        .await
        .unwrap();
    wait(|| {
        consumer
            .lock()
            .runtime
            .live
            .get(&donor_id)
            .is_some_and(|l| l.offers.contains(&Provider::Codex))
    })
    .await;
    let blocked = proxy::circle("local", &consumer, request(Provider::Codex, "prompts-off")).await;
    assert_eq!(blocked.status(), 503);
    let blocked_body =
        String::from_utf8_lossy(&blocked.into_body().collect().await.unwrap().to_bytes())
            .to_string();
    assert!(
        blocked_body.contains("Use Pool"),
        "expected truthful Use Pool 503 hint, got: {blocked_body}"
    );

    tasks.shutdown().await;
}

#[tokio::test]
async fn duplicate_account_shadowed_and_automatic_handoff() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
    let mut tasks = JoinSet::new();
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let st_a = Arc::new(ProviderState::default());
    let st_b = Arc::new(ProviderState::default());

    let node_a = node(
        Paths {
            home: dir_a.path().into(),
        },
        0,
        &mut tasks,
        st_a,
    )
    .await;
    let node_b = node(
        Paths {
            home: dir_b.path().into(),
        },
        1,
        &mut tasks,
        st_b,
    )
    .await;

    // Give both peers the exact same Codex email (in id_token JWT payload) to trigger duplicate arbitration.
    let jwt_payload = B64.encode(r#"{"email":"shared@example.com"}"#);
    let fake_id_token = format!("eyJhbGciOiJub25lIn0.{jwt_payload}.sig");
    for (i, n) in [&node_a, &node_b].iter().enumerate() {
        config::write_json(
            &n.donor.logins.file(Provider::Codex),
            &json!({"tokens":{"access_token":format!("standin-{i}"),"id_token":fake_id_token}}),
        )
        .unwrap();
    }

    // Pair mutually with both peers contributing Codex.
    let code = node_a.invite().await.unwrap();
    node_b.join(&code).await.unwrap();
    let id_a = node_a.endpoint.id();
    let id_b = node_b.endpoint.id();
    let phrase = node_a.lock().record.peers[&id_b].phrase.clone();
    node_a
        .action(&json!({"op":"approve","id":id_b,"phrase":phrase,"label":"Bob","may_consume":true,"may_receive_prompts":true}))
        .await
        .unwrap();
    node_b
        .action(&json!({"op":"approve","id":id_a,"phrase":phrase,"label":"Alice","may_consume":true,"may_receive_prompts":true}))
        .await
        .unwrap();

    // Node A starts sharing earlier than Node B.
    node_a
        .lock()
        .runtime
        .sharing_since
        .insert("codex".into(), 1000);
    node_b
        .lock()
        .runtime
        .sharing_since
        .insert("codex".into(), 2000);
    node_a
        .action(&json!({"op":"limits","providers":[Provider::Codex],"limits":{"slots":0,"five_hours":500_000,"week":2_000_000}}))
        .await
        .unwrap();
    node_b
        .action(&json!({"op":"limits","providers":[Provider::Codex],"limits":{"slots":0,"five_hours":500_000,"week":2_000_000}}))
        .await
        .unwrap();

    // Wait for heartbeats to settle: Alice stays active (`sharing`), Bob is shadowed (`duplicate`)!
    wait(|| {
        let va = node_a.view();
        let vb = node_b.view();
        let a_codex = va["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == "codex")
            .unwrap();
        let b_codex = vb["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == "codex")
            .unwrap();
        a_codex["state"] == "sharing" && b_codex["state"] == "duplicate"
    })
    .await;

    let vb = node_b.view();
    let b_codex = vb["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "codex")
        .unwrap();
    assert_eq!(b_codex["state"], "duplicate");
    assert!(b_codex["reason"].as_str().unwrap_or("").contains("Alice"));
    assert!(vb["offering_providers"].as_array().unwrap().is_empty());

    // Alice pauses sharing -> Bob automatically takes over and becomes `sharing`!
    node_a
        .action(&json!({"op":"pause","paused":true}))
        .await
        .unwrap();
    wait(|| {
        let vb = node_b.view();
        let b_codex = vb["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == "codex")
            .unwrap();
        b_codex["state"] == "sharing"
            && vb["offering_providers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p == "codex")
    })
    .await;

    tasks.shutdown().await;
}
