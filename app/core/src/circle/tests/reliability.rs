//! What must hold when something goes wrong: a request fails, a circle stops in the middle of
//! one, a file is damaged, a friend goes away.
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A donor and a consumer, paired and ready.
async fn duo(
    tasks: &mut JoinSet<()>,
    dir: &std::path::Path,
) -> (Arc<Node>, Arc<Node>, Arc<ProviderState>) {
    let state = Arc::new(ProviderState::default());
    let home = |name: &str| Paths {
        home: dir.join(name),
    };
    let donor = node(home("donor"), 0, tasks, state.clone()).await;
    let consumer = node(home("consumer"), 1, tasks, Default::default()).await;
    pair(&consumer, &donor).await;
    wait(|| ready(&consumer, &donor)).await;
    (donor, consumer, state)
}

async fn start(base: &Paths, id: &str, init: Value) -> Result<service::Service> {
    service::start_circle(base, id, 0, false, &init).await
}

/// One request on its own connection. The body may be shorter than it says.
async fn raw(port: u16, head: &str, body: &str, len: usize) -> tokio::net::TcpStream {
    let mut c = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let msg = format!("{head}\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {len}\r\n\r\n{body}");
    c.write_all(msg.as_bytes()).await.unwrap();
    c
}
async fn status(c: &mut tokio::net::TcpStream) -> u16 {
    let mut buf = [0; 1024];
    let n = timeout(Duration::from_secs(5), c.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8_lossy(&buf[..n]).into_owned();
    text.split(' ').nth(1).unwrap().parse().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_requests_that_may_have_cost_something_stay_charged() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    let (donor, consumer, state) = duo(&mut tasks, tmp.path()).await;
    let id = consumer.endpoint.id();
    let served = || donor.lock().record.ledger.served(id);

    // Counting tokens runs no model: only the request's own size counts.
    let mut req = request(Provider::Claude, "count");
    *req.uri_mut() = "/anthropic/v1/messages/count_tokens".parse().unwrap();
    let res = proxy::circle("local", &consumer, req).await;
    assert_eq!(res.status(), 200);
    res.into_body().collect().await.unwrap();
    wait(|| donor.lock().runtime.active.is_empty()).await;
    assert!((1..1000).contains(&served()), "{}", served());

    // Refused outright, many times over the cap of what they reserved.
    let before = served();
    for code in [400, 403, 404, 413, 422, 500, 502, 503, 529] {
        state.fail.store(code, SeqCst);
        for _ in 0..3 {
            let res = proxy::circle("local", &consumer, request(Provider::Codex, "e")).await;
            assert_eq!(res.status().as_u16() as usize, code);
            res.into_body().collect().await.unwrap();
        }
    }
    wait(|| donor.lock().runtime.active.is_empty()).await;
    assert_eq!(served(), before);
    assert_eq!(state.count.load(SeqCst), 27);

    // The model may have run behind a gateway timeout.
    state.fail.store(504, SeqCst);
    let res = proxy::circle("local", &consumer, request(Provider::Codex, "e")).await;
    assert_eq!(res.status(), 504);
    drop(res);
    wait(|| donor.lock().runtime.active.is_empty()).await;
    assert!(served() > before + 128_000);

    // The login went away before the request left this device.
    state.fail.store(0, SeqCst);
    let before = served();
    std::fs::remove_file(donor.donor.logins.file(Provider::Codex)).unwrap();
    let calls = state.count.load(SeqCst);
    let res = proxy::circle("local", &consumer, request(Provider::Codex, "e")).await;
    assert_ne!(res.status(), 200);
    drop(res);
    wait(|| donor.lock().runtime.active.is_empty()).await;
    assert_eq!((served(), state.count.load(SeqCst)), (before, calls));
    tasks.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_401_does_not_reject_the_renewed_login() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    let (donor, consumer, state) = duo(&mut tasks, tmp.path()).await;
    state.fail.store(401, SeqCst);
    state.gate_fail.store(true, SeqCst);
    let c = consumer.clone();
    let first = tokio::spawn(async move {
        proxy::circle("local", &c, request(Provider::Codex, "e"))
            .await
            .status()
    });
    wait(|| state.active.load(SeqCst) == 1).await;
    // The CLI renews the login while the old token's request is on its way.
    config::write_json(
        &donor.donor.logins.file(Provider::Codex),
        &json!({"tokens":{"access_token":"standin-9"}}),
    )
    .unwrap();
    state.fail.store(0, SeqCst);
    state.release.notify_one();
    assert_ne!(first.await.unwrap(), 200);
    assert!(donor.donor.current_logins().contains(&Provider::Codex));
    assert_eq!(
        donor.lock().record.ledger.served(consumer.endpoint.id()),
        0,
        "a 401 costs nothing"
    );
    wait(|| ready(&consumer, &donor)).await;
    let (by, stream) = begin(&consumer, Provider::Codex, "again").await;
    assert_eq!(by, 9);
    finish(stream).await;
    tasks.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edits_conflict_only_with_edits_and_spare_running_work() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    let (a, b, a_state) = duo(&mut tasks, tmp.path()).await;
    let (a_id, b_id) = (a.endpoint.id(), b.endpoint.id());
    let revision = a.view()["revision"].as_u64().unwrap();
    let writes = a.lock().record.revision;
    let (_, stream) = begin(&b, Provider::Codex, "x").await;
    finish(stream).await;
    wait(|| a.lock().record.ledger.served(b_id) == 17).await;
    assert!(a.lock().record.revision > writes);
    assert_eq!(a.view()["revision"], revision, "a friend's request");
    let mut save = json!({"op":"limits","providers":Provider::ALL,"expected_revision":revision,
        "limits":{"five_hours":1_000_000,"week":2_000_000}});
    let saved = a.action(&save).await.unwrap();
    assert_eq!(saved["revision"], revision + 1);
    assert_eq!(
        service::summary_in(&a.base, "default").unwrap()["revision"],
        revision + 1
    );
    save["limits"]["five_hours"] = json!(1);
    assert!(a.action(&save).await.is_err(), "a real conflict");

    // Both directions at work. A new name, a cap and one more permission touch neither.
    let set = |id: EndpointId, share: bool, receive: bool| {
        json!({"op":"approve","id":id,"label":"Renamed","may_consume":share,
            "may_receive_prompts":receive,"custom_limits":true,
            "limits":{"five_hours":900_000,"week":1_900_000}})
    };
    let (_, on_a) = begin(&b, Provider::Codex, "hold").await;
    a.action(&set(b_id, true, true)).await.unwrap();
    b.action(&set(a_id, true, true)).await.unwrap();
    wait(|| ready(&a, &b)).await;
    let (_, on_b) = begin(&a, Provider::Codex, "hold").await;
    assert_eq!(a_state.active.load(SeqCst), 1);
    let conn = |n: &Node, id| n.lock().runtime.live[&id].conn.stable_id();
    let was = conn(&a, b_id);
    // Taking back one permission ends what it allowed, and only that.
    a.action(&set(b_id, false, true)).await.unwrap();
    let cut = timeout(Duration::from_secs(3), axum::body::to_bytes(on_a, 4096)).await;
    assert!(cut.unwrap().is_err());
    wait(|| a_state.active.load(SeqCst) == 0).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(b.lock().runtime.active.get(&a_id), Some(&1));
    assert_eq!(conn(&a, b_id), was);
    b.action(&set(a_id, false, true)).await.unwrap();
    let cut = timeout(Duration::from_secs(3), axum::body::to_bytes(on_b, 4096)).await;
    assert!(cut.unwrap().is_err());
    assert_eq!(conn(&a, b_id), was);
    tasks.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_circle_restarts_as_soon_as_it_stopped_whatever_clients_do() {
    let case = |case: &'static str| async move {
        let mut tasks = JoinSet::new();
        let tmp = tempfile::tempdir().unwrap();
        let state = Arc::new(ProviderState::default());
        let home = tmp.path().join("donor");
        let donor = node(Paths { home }, 0, &mut tasks, state).await;
        let base = Paths {
            home: tmp.path().join("me"),
        };
        let code = donor.invite().await.unwrap();
        let s = start(&base, "default", json!({"op":"join","code":code}))
            .await
            .unwrap();
        approve(&donor, &s.node, true, false).await;
        approve(&s.node, &donor, false, true).await;
        if case == "stream" {
            wait(|| ready(&s.node, &donor)).await;
        } else if case == "waiting" {
            // Nobody to ask: the request waits for the friend to come back.
            tasks.shutdown().await;
            donor.endpoint.close().await;
        }
        let key = config::local_settings(&base, false).unwrap().local_key;
        let body = json!({"model":"gpt-5","stream":true,"store":true,
            "input":[{"role":"user","content":"hold"}]})
        .to_string();
        let head = format!("POST /v1/responses HTTP/1.1\r\nauthorization: Bearer {key}\r\nuser-agent: codex_exec/1\r\noriginator: codex_exec\r\nsession-id: s\r\ncontent-type: application/json");
        let port = s.port;
        let mut c = match case {
            "idle" => raw(port, "GET /v1/whoami HTTP/1.1", "", 0).await,
            "upload" => raw(port, &head, &body, body.len() + 100).await,
            _ => raw(port, &head, &body, body.len()).await,
        };
        match case {
            "idle" => assert_eq!(status(&mut c).await, 401),
            "stream" => assert_eq!(status(&mut c).await, 200),
            _ => sleep(Duration::from_millis(400)).await,
        }
        let old = s.node.clone();
        let at = Instant::now();
        s.stop().await;
        assert!(at.elapsed() < Duration::from_secs(6), "{case}");
        // The old one can write nothing, although something still holds it.
        let late = old.update(&mut old.lock(), |r| {
            r.name = "Late".into();
            Ok(())
        });
        assert_eq!(late.unwrap_err(), STOPPED);
        let s = start(&base, "default", json!({}))
            .await
            .unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(s.name(), "Friday");
        s.stop().await;
        service::leave_circle(&base, "default").await.unwrap();
        drop(c);
        tasks.shutdown().await;
    };
    tokio::join!(
        case("idle"),
        case("upload"),
        case("waiting"),
        case("stream")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopping_from_outside_is_never_missed_and_never_claimed() {
    let tmp = tempfile::tempdir().unwrap();
    let base = Paths {
        home: tmp.path().into(),
    };
    let s = start(&base, "default", json!({"op":"create","name":"x"}))
        .await
        .unwrap();
    // One set of logins, one pool.
    let second = start(&base, "c-second01", json!({"op":"create","name":"y"})).await;
    assert!(second.is_err());
    assert!(!service::circle_paths(&base, "c-second01")
        .unwrap()
        .home
        .join("circle.json")
        .exists());

    let paths = base.clone();
    let asked = tokio::spawn(async move { service::command(&paths, &json!({"op":"stop"})).await });
    // The owner starts waiting only after the request came in.
    sleep(Duration::from_millis(700)).await;
    timeout(Duration::from_secs(1), s.shutdown_signal().requested())
        .await
        .expect("the request was kept");
    s.stop().await;
    let v = asked.await.unwrap().unwrap();
    assert_eq!(
        (&v["stopped"], &v["running"]),
        (&json!(true), &json!(false))
    );
    let v = service::command(&base, &json!({"op":"stop"}))
        .await
        .unwrap();
    assert_eq!(
        (&v["stopped"], &v["was_running"]),
        (&json!(true), &json!(false))
    );

    // A process that holds the circle and answers nothing.
    let lock = std::fs::File::options()
        .write(true)
        .open(base.home.join("circle/lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let v = service::command(&base, &json!({"op":"stop"}))
        .await
        .unwrap();
    assert_eq!(
        (&v["stopped"], &v["running"]),
        (&json!(false), &json!(true))
    );
    assert!(service::stop_all_external(&base, None).await.is_err());
    assert!(service::stop_all_external(&base, Some("default"))
        .await
        .is_ok());
    assert!(service::leave_circle(&base, "default").await.is_err());
    assert!(base.home.join("circle.json").exists());
    lock.unlock().unwrap();
    service::leave_circle(&base, "default").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pages_of_other_sites_cannot_use_the_local_port() {
    let tmp = tempfile::tempdir().unwrap();
    let base = Paths {
        home: tmp.path().into(),
    };
    let s = start(&base, "default", json!({"op":"create","name":"x"}))
        .await
        .unwrap();
    let admin: Value = config::read_json(&base.home.join("circle/admin.json")).unwrap();
    let admin = admin["key"].as_str().unwrap();
    let local = config::local_settings(&base, false).unwrap().local_key;
    let own = format!("http://127.0.0.1:{}", s.port);
    for (origin, ok) in [
        (None, true),
        (Some(own.as_str()), true),
        (Some("https://evil.example"), false),
        (Some("http://127.0.0.1:1"), false),
        (Some("null"), false),
    ] {
        let origin = origin.map_or(String::new(), |o| format!("\r\nOrigin: {o}"));
        let head = format!("POST /circle HTTP/1.1\r\nContent-Type: application/json\r\nx-circle-key: {admin}{origin}");
        let mut c = raw(s.port, &head, r#"{"op":"peers"}"#, 14).await;
        assert_eq!(status(&mut c).await, if ok { 200 } else { 403 }, "{head}");
        let head = format!("GET /v1/whoami HTTP/1.1\r\nauthorization: Bearer {local}{origin}");
        let mut c = raw(s.port, &head, "", 0).await;
        assert_eq!(status(&mut c).await, if ok { 200 } else { 403 }, "{head}");
    }
    s.stop().await;
}

/// Too large for a circle: refused while it arrives, not after all of it was kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_over_the_limit_is_refused_while_it_arrives() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("me");
    let me = node(Paths { home }, 0, &mut tasks, Default::default()).await;
    const CHUNK: usize = 64 * 1024;
    // Arrives in pieces, without end, and counts what is taken of each stream independently.
    let endless = |given: Option<usize>, key: &str| {
        let read = Arc::new(AtomicUsize::new(0));
        let counter = read.clone();
        let chunks = futures_util::stream::repeat_with(move || {
            counter.fetch_add(CHUNK, SeqCst);
            Ok::<_, std::io::Error>(vec![b' '; CHUNK])
        });
        // Once refused, the rest is dropped slowly enough to see when the answer came.
        let chunks = futures_util::StreamExt::then(chunks, |c| async {
            sleep(Duration::from_millis(1)).await;
            c
        });
        let mut req = Request::post("/v1/responses").header("authorization", key);
        if let Some(n) = given {
            req = req.header("content-length", n);
        }
        (req.body(Body::from_stream(chunks)).unwrap(), read)
    };
    let refused = |given| {
        let (req, read) = endless(given, "Bearer local");
        let me = me.clone();
        async move {
            let res = proxy::circle("local", &me, req).await;
            let taken = read.load(SeqCst);
            assert_eq!(res.status(), 413);
            assert!(res.headers().contains_key(protocol::REQUEST_ID_HEADER));
            let body = res.into_body().collect().await.unwrap().to_bytes();
            assert!(String::from_utf8_lossy(&body).contains("limited to 4 MiB"));
            taken
        }
    };
    let slack = 32 * CHUNK;
    let taken = refused(None).await;
    assert!(
        (request::BODY..request::BODY + slack).contains(&taken),
        "{taken}"
    );
    let taken = refused(Some(request::BODY + 1)).await;
    assert!(taken < slack, "its length says enough: {taken}");
    // A stranger is turned away before any of its own body is read, even while earlier drains finish.
    let (unauth_req, unauth_read) = endless(None, "Bearer other");
    let res = proxy::circle("local", &me, unauth_req).await;
    assert_eq!((res.status().as_u16(), unauth_read.load(SeqCst)), (401, 0));

    // Exactly the limit is not too large; the policy looks at it.
    let full = Request::post("/v1/responses")
        .header("authorization", "Bearer local")
        .body(Body::from(vec![b' '; request::BODY]))
        .unwrap();
    assert_ne!(proxy::circle("local", &me, full).await.status(), 413);

    // Over a real connection, a client that sends all of it first still gets the answer.
    let base = Paths {
        home: tmp.path().join("service"),
    };
    let create = json!({"op":"create","name":"x"});
    let s = start(&base, "default", create).await.unwrap();
    let local = config::local_settings(&base, false).unwrap().local_key;
    let head = format!("POST /v1/responses HTTP/1.1\r\nauthorization: Bearer {local}");
    let body = " ".repeat(8 * 1024 * 1024);
    let mut c = raw(s.port, &head, &body, body.len()).await;
    assert_eq!(status(&mut c).await, 413);
    s.stop().await;
    tasks.shutdown().await;
}

fn spent(peer: EndpointId, tokens: u64) -> admission::Ledger {
    serde_json::from_value(json!({"charges":[{"peer":peer,"at":now() - 10,"id":"one",
        "tokens":tokens,"provider":"codex","account_id":"codex","input_tokens":0,"output_tokens":0}],
        "bench":{"codex":now() + 3000}}))
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn leaving_and_joining_never_forgets_what_was_spent() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("friend");
    let friend = node(Paths { home }, 0, &mut tasks, Default::default()).await;
    let peer = friend.endpoint.id();
    let base = Paths {
        home: tmp.path().join("me"),
    };
    let shared = base.home.join("circle/ledger.json");
    let circle = base.home.join("circle.json");

    // Spent in one circle, then left.
    let s = start(&base, "default", json!({"op":"create","name":"x"}))
        .await
        .unwrap();
    let node = s.node.clone();
    node.update(&mut node.lock(), |r| {
        r.ledger = spent(peer, 500);
        Ok(())
    })
    .unwrap();
    drop(node);
    s.stop().await;
    // It cannot be recorded, so nothing is removed.
    std::fs::write(&shared, "{damaged").unwrap();
    assert!(service::leave_circle(&base, "default").await.is_err());
    assert!(circle.exists());
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), "{damaged");
    // The same charge is there already, at a smaller size.
    config::write_json(&shared, &spent(peer, 200)).unwrap();
    service::leave_circle(&base, "default").await.unwrap();
    assert!(!circle.exists());
    let kept: admission::Ledger = config::read_json(&shared).unwrap();
    assert_eq!(kept.served(peer), 500);

    // Joining fails: the record stays for the next try.
    let code = friend.invite().await.unwrap();
    friend.action(&json!({"op":"clear_invites"})).await.unwrap();
    assert!(start(&base, "default", json!({"op":"join","code":code}))
        .await
        .is_err());
    assert!(!circle.exists());
    let kept: admission::Ledger = config::read_json(&shared).unwrap();
    assert_eq!(kept.served(peer), 500);
    // Damaged is not empty: no circle starts without the record.
    let good = std::fs::read(&shared).unwrap();
    std::fs::write(&shared, "{damaged").unwrap();
    let create = json!({"op":"create","name":"y"});
    let refused = start(&base, "default", create.clone()).await;
    assert!(refused.err().unwrap().contains("ledger.json"));
    assert!(!circle.exists());
    std::fs::write(&shared, good).unwrap();

    let s = start(&base, "default", create).await.unwrap();
    let r = s.node.lock().record.clone();
    assert_eq!(r.ledger.served(peer), 500);
    assert!(r.ledger.bench_until("codex", Provider::Codex).is_some());
    assert!(!shared.exists(), "taken over");
    s.stop().await;
    tasks.shutdown().await;
}

#[tokio::test]
async fn resetting_a_damaged_circle_keeps_the_promised_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let base = Paths {
        home: tmp.path().into(),
    };
    for (id, backup) in [
        ("default", "circle.json.bak"),
        ("c-test1234", "circle-c-test1234.json.bak"),
    ] {
        let cp = service::circle_paths(&base, id).unwrap();
        std::fs::create_dir_all(&cp.home).unwrap();
        std::fs::write(cp.home.join("circle.json"), "{broken").unwrap();
        service::leave_circle(&base, id).await.unwrap();
        assert!(!cp.home.join("circle.json").exists());
        let kept = std::fs::read_to_string(base.home.join(backup)).unwrap();
        assert_eq!(kept, "{broken", "{id}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_friend_stops_calling_until_paired_again() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    let (a, b, _) = duo(&mut tasks, tmp.path()).await;
    let (a_id, b_id) = (a.endpoint.id(), b.endpoint.id());
    a.action(&json!({"op":"revoke","id":b_id})).await.unwrap();
    wait(|| b.view()["peers"][0]["revoked_by_remote"] == true).await;
    let revision = b.lock().record.revision;
    sleep(Duration::from_secs(5)).await;
    assert_eq!(b.lock().record.revision, revision, "no call, no answer");
    assert!(b.lock().runtime.live.is_empty());

    let code = a.invite().await.unwrap();
    b.join(&code).await.unwrap();
    assert_eq!(b.view()["peers"][0]["revoked_by_remote"], false);
    assert!(!b.lock().record.peers[&a_id].approved, "from the beginning");
    approve(&b, &a, false, true).await;
    approve(&a, &b, true, false).await;
    wait(|| ready(&b, &a)).await;
    tasks.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_invitation_can_be_tried_again_by_the_same_device_only() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    let mut n = vec![];
    for i in 0..3 {
        let home = tmp.path().join(i.to_string());
        n.push(node(Paths { home }, i, &mut tasks, Default::default()).await);
    }
    let code = n[0].invite().await.unwrap();
    // Cut off after the inviter saved the friend, and before this side did.
    let conn = n[1]
        .endpoint
        .connect(n[0].address().unwrap(), ALPN)
        .await
        .unwrap();
    let (mut tx, mut rx) = conn.open_bi().await.unwrap();
    let addr = n[1].address().unwrap();
    let hello = mesh::Hello::Pair {
        code: code.clone(),
        addr,
    };
    mesh::write(&mut tx, &hello).await.unwrap();
    assert!(mesh::read::<bool>(&mut rx).await.unwrap());
    conn.close(0u32.into(), b"");
    assert!(n[1].lock().record.peers.is_empty());

    n[1].join(&code).await.unwrap();
    assert!(n[2].join(&code).await.is_err(), "another device");
    approve(&n[0], &n[1], true, false).await;
    assert!(n[1].join(&code).await.is_err(), "approved already");
    approve(&n[1], &n[0], false, true).await;
    wait(|| ready(&n[1], &n[0])).await;
    tasks.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strangers_learn_nothing_and_a_new_connection_replaces_a_silent_one() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    let home = |name: &str| Paths {
        home: tmp.path().join(name),
    };
    let init = Init {
        name: "Friday".into(),
        my_name: "Ada".into(),
        ..Default::default()
    };
    let a = node_in(home("a"), init, 0, &mut tasks, Default::default()).await;
    // Something to claim, so that leaving it out shows.
    let jwt = {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
        format!("e30.{}.x", B64.encode(r#"{"email":"ada@example.com"}"#))
    };
    config::write_json(
        &a.donor.logins.file(Provider::Codex),
        &json!({"tokens":{"access_token":"standin-0","id_token":jwt}}),
    )
    .unwrap();
    // The friend's side is played by hand, so its own calls must not interfere.
    let mut theirs = JoinSet::new();
    let init = Init {
        name: "Friday".into(),
        circle: Some(a.lock().record.circle.clone()),
        ..Default::default()
    };
    let b = node_in(home("b"), init, 1, &mut theirs, Default::default()).await;
    let code = a.invite().await.unwrap();
    b.join(&code).await.unwrap();
    theirs.shutdown().await;
    wait(|| a.lock().runtime.live.is_empty()).await;
    let connect = || async {
        let conn = b
            .endpoint
            .connect(a.address().unwrap(), ALPN)
            .await
            .unwrap();
        let (mut tx, rx) = conn.open_bi().await.unwrap();
        mesh::write(&mut tx, &mesh::Hello::Connect).await.unwrap();
        (conn, tx, rx)
    };
    let id = b.endpoint.id();
    let live = || a.lock().runtime.live.get(&id).map(|l| l.conn.stable_id());

    wait(|| !a.local_claims(&a.lock()).is_empty()).await;
    let (first, _tx, mut rx) = connect().await;
    let seen: Value = mesh::read(&mut rx).await.unwrap();
    assert_eq!(
        (&seen["approved"], &seen["claims"]),
        (&json!(false), &json!([]))
    );
    for field in ["name", "gov_have", "governance"] {
        assert!(seen.get(field).is_none(), "{field}");
    }
    let held = live().unwrap();

    // A second connection while the first one works.
    let (second, _tx2, _rx2) = connect().await;
    let why = timeout(Duration::from_secs(3), second.closed())
        .await
        .unwrap();
    assert!(why.to_string().contains("duplicate"), "{why}");
    assert_eq!(live(), Some(held));
    // The first one has said nothing for a while.
    let phrase = a.lock().record.peers[&id].phrase.clone();
    let approve = json!({"op":"approve","id":id,"phrase":phrase,"may_consume":true});
    a.action(&approve).await.unwrap();
    a.lock().runtime.live.get_mut(&id).unwrap().at -= Duration::from_secs(10);
    let (_third, mut tx3, mut rx3) = connect().await;
    let why = timeout(Duration::from_secs(3), first.closed())
        .await
        .unwrap();
    assert!(why.to_string().contains("replaced"), "{why}");
    // Before B confirms approval on the wire, A withholds its display name (mutual approval).
    let seen: Value = mesh::read(&mut rx3).await.unwrap();
    assert!(seen.get("name").is_none(), "name waits for mutual approval");
    assert_eq!(seen["claims"].as_array().unwrap().len(), 1);
    assert_eq!(seen["gov_have"]["epoch"], 1);
    assert!(seen.get("governance").is_none(), "only to an app that asks");
    assert!(!seen.to_string().contains("ada@example.com"));
    // Once B replies with approved=true, A's next heartbeat includes its display name.
    mesh::write(
        &mut tx3,
        &json!({
            "approved": true,
            "offers": [],
            "address": b.address().unwrap(),
            "claims": [],
        }),
    )
    .await
    .unwrap();
    let seen: Value = mesh::read(&mut rx3).await.unwrap();
    assert_eq!(seen["name"], "Ada");
    assert!(!seen.to_string().contains("ada@example.com"));
    tasks.shutdown().await;
}

#[tokio::test]
async fn a_panic_under_the_lock_does_not_take_the_circle_down() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().into();
    let n = node(Paths { home }, 0, &mut tasks, Default::default()).await;
    let other = n.clone();
    let panicked = std::thread::spawn(move || {
        let _st = other.lock();
        panic!("on purpose");
    })
    .join();
    assert!(panicked.is_err());
    assert_eq!(n.view()["name"], "Friday");
    n.action(&json!({"op":"pause","paused":true}))
        .await
        .unwrap();
    tasks.shutdown().await;
}

#[tokio::test]
async fn leaving_with_empty_circle_id_never_deletes_app_home() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths {
        home: tmp.path().into(),
    };
    let keep = paths.home.join("app.json");
    std::fs::write(&keep, b"{}").unwrap();
    std::fs::write(paths.home.join("circle.json"), b"{bad").unwrap();
    service::leave_circle(&paths, "").await.unwrap();
    assert!(
        paths.home.exists() && keep.exists(),
        "empty circle_id must never wipe app home"
    );
    assert!(paths.home.join("circle.json.bak").exists());
}
