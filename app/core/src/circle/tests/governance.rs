//! Admin documents between friends, over real loopback QUIC.
use super::*;
use admin::{Governance, Signed};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};

/// A founder and `more` members, named Ada, Bo, Cy and Di. Nobody is paired yet.
async fn circle(
    tasks: &mut JoinSet<()>,
    dir: &std::path::Path,
    more: usize,
) -> (Vec<Arc<Node>>, Vec<Arc<ProviderState>>) {
    let (mut nodes, mut states): (Vec<Arc<Node>>, Vec<_>) = Default::default();
    for (i, name) in ["Ada", "Bo", "Cy", "Di"].iter().take(more + 1).enumerate() {
        let founder = nodes.first();
        let mut init = Init {
            name: "Friday".into(),
            circle: founder.map(|n| n.lock().record.circle.clone()),
            my_name: name.to_string(),
            ..Default::default()
        };
        if founder.is_none() {
            // As `create` does.
            init.circle = None;
        }
        let home = dir.join(name);
        let state = Arc::new(ProviderState::default());
        nodes.push(node_in(Paths { home }, init, i, tasks, state.clone()).await);
        states.push(state);
    }
    (nodes, states)
}

/// Everything that decides what this device shares, with whom and how much.
fn own(n: &Node) -> String {
    let r = n.lock().record.clone();
    let peers: Vec<_> = r
        .peers
        .values()
        .map(|p| {
            json!([
                p.label,
                p.approved,
                p.may_consume,
                p.may_receive_prompts,
                p.limits,
                p.custom_limits,
                p.phrase,
                p.revoked_by_remote
            ])
        })
        .collect();
    json!([r.limits, r.providers, r.accounts, r.paused, peers]).to_string()
}

async fn act(n: &Node, args: Value) -> Result<Value> {
    n.action(&args).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn admin_documents_reach_every_friend_and_change_nothing_of_theirs() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    // Ada founded the circle. Cy is paired with Bo only.
    let (n, states) = circle(&mut tasks, tmp.path(), 2).await;
    let (ada, bo, cy) = (&n[0], &n[1], &n[2]);
    pair(ada, bo).await;
    pair(cy, bo).await;
    wait(|| ready(ada, bo) && ready(cy, bo)).await;
    // A stream that runs through everything below.
    let (_, stream) = begin(cy, Provider::Codex, "hold").await;
    let before: Vec<_> = n.iter().map(|n| own(n)).collect();
    let unchanged = |step: &str| {
        for (node, was) in n.iter().zip(&before) {
            assert_eq!(&own(node), was, "{step}");
        }
    };

    assert_eq!(ada.view()["role"], "admin");
    assert_eq!(ada.view()["joined_via"], "created");
    wait(|| cy.view()["admin"]["label"] == "Ada").await;
    let v = cy.view();
    assert_eq!(v["admin"]["verified"], "anchored");
    assert_eq!(v["admin"]["paired"], false, "known without being a friend");
    assert_eq!(
        (&v["role"], &v["is_admin"]),
        (&json!("member"), &json!(false))
    );
    assert_eq!(v["joined_via"], "invited");
    wait(|| {
        bo.view()["peers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["remote_name"] == "Ada")
    })
    .await;

    // The policy travels through Bo and waits to be read.
    let seen = cy.view()["revision"].clone();
    act(
        ada,
        json!({"op":"policy_set","welcome":"Be kind","providers":["codex"],
        "pool":{"five_hours":111,"week":222},"member":{"five_hours":11,"week":22}}),
    )
    .await
    .unwrap();
    wait(|| cy.view()["policy"]["welcome"] == "Be kind").await;
    let v = cy.view();
    assert_eq!(v["policy_unseen"], true);
    assert_eq!(v["policy"]["signed_by"], json!(ada.endpoint.id()));
    assert_eq!(v["revision"], seen, "an open form stays valid");
    assert_eq!(ada.view()["policy_unseen"], false, "Ada wrote it");
    unchanged("policy received");
    assert!(act(cy, json!({"op":"policy_set","welcome":"Mine"}))
        .await
        .is_err());
    assert!(act(cy, json!({"op":"admin_add","id":bo.endpoint.id()}))
        .await
        .is_err());
    let version = json!({"epoch":v["policy"]["epoch"],"seq":v["policy"]["seq"]});
    let with = |op: &str, more: Value| {
        let mut args = version.clone();
        args["op"] = json!(op);
        service::extend(&mut args, more);
        args
    };
    act(cy, with("policy_ack", json!({}))).await.unwrap();
    assert_eq!(cy.view()["policy_unseen"], false);
    unchanged("policy read");

    // A co-admin may edit the policy, and only that.
    act(ada, json!({"op":"admin_add","id":bo.endpoint.id()}))
        .await
        .unwrap();
    wait(|| bo.view()["role"] == "co_admin" && cy.view()["admins"][0]["paired"] == true).await;
    assert_eq!(cy.view()["peers"][0]["role"], "co_admin");
    assert_eq!(cy.view()["policy_unseen"], true, "a new epoch");
    assert_eq!(bo.view()["can"]["manage_admins"], false);
    assert!(act(bo, json!({"op":"admin_remove","id":bo.endpoint.id()}))
        .await
        .is_err());
    act(bo, json!({"op":"policy_set","invites":"admins"}))
        .await
        .unwrap();
    wait(|| cy.view()["can"]["invite"] == false).await;
    assert_eq!(cy.view()["policy"]["welcome"], "Be kind", "kept");
    assert!(act(cy, json!({"op":"invite"}))
        .await
        .unwrap_err()
        .contains("only its admins"));
    assert!(bo.invite().await.is_ok() && ada.invite().await.is_ok());
    // An edit made from an old copy is refused.
    let mut stale = json!({"op":"policy_set","welcome":"Old"});
    stale["expected_policy"] = version.clone();
    assert!(act(ada, stale)
        .await
        .unwrap_err()
        .contains("changed elsewhere"));
    assert!(
        act(cy, with("policy_apply", json!({"pool":true})))
            .await
            .is_err(),
        "old version"
    );

    // Removed, Bo can sign nothing, and Ada's signature replaces Bo's.
    wait(|| ada.view()["policy"]["signed_by"] == json!(bo.endpoint.id())).await;
    act(ada, json!({"op":"admin_remove","id":bo.endpoint.id()}))
        .await
        .unwrap();
    wait(|| {
        bo.view()["role"] == "member"
            && cy.view()["policy"]["signed_by"] == json!(ada.endpoint.id())
    })
    .await;
    assert!(act(bo, json!({"op":"policy_set","welcome":"Mine"}))
        .await
        .is_err());

    // The role moves on, and with it the policy. Bo's device signs the rest by itself.
    wait(|| {
        let st = ada.lock();
        let want = admin::have(&st.record, &st.standing);
        st.runtime
            .exchange
            .get(&bo.endpoint.id())
            .and_then(|e| e.have_for_test())
            == Some(&want)
    })
    .await;
    let transfer = json!({"op":"admin_transfer","id":bo.endpoint.id()});
    assert!(
        act(ada, transfer.clone()).await.is_err(),
        "not without asking"
    );
    let mut confirmed = transfer;
    confirmed["confirm"] = json!(true);
    act(ada, confirmed).await.unwrap();
    assert_eq!(ada.view()["transfer_pending"], true);
    assert!(act(ada, json!({"op":"policy_set","welcome":"Late"}))
        .await
        .is_err());
    wait(|| {
        n.iter().all(|n| {
            n.view()["admin"]["id"] == json!(bo.endpoint.id())
                && n.view()["transfer_pending"] == false
        })
    })
    .await;
    assert_eq!(bo.view()["role"], "admin");
    assert_eq!(ada.view()["role"], "member");
    assert_eq!(cy.view()["admin"]["label"], "Bo");
    assert_eq!(cy.view()["policy"]["welcome"], "Be kind");
    unchanged("everything received");

    // Cy's own decision copies the caps, and nothing else.
    let v = cy.view()["policy"].clone();
    let apply = json!({"op":"policy_apply","epoch":v["epoch"],"seq":v["seq"],"pool":true});
    act(cy, apply).await.unwrap();
    let (was, is): (Value, Value) = (
        serde_json::from_str(&before[2]).unwrap(),
        serde_json::from_str(&own(cy)).unwrap(),
    );
    assert_eq!(
        is[0],
        json!({"five_hours":111,"week":222,"slots":was[0]["slots"]})
    );
    for i in 1..5 {
        assert_eq!(is[i], was[i]);
    }
    let v = cy.view()["policy"].clone();
    let apply = json!({"op":"policy_apply","epoch":v["epoch"],"seq":v["seq"],"member":true});
    act(cy, apply).await.unwrap();
    let p = cy.view()["peers"][0].clone();
    assert_eq!(p["limits"]["five_hours"], 11);
    assert_eq!(
        (&p["may_consume"], &p["may_receive_prompts"]),
        (&json!(false), &json!(true))
    );

    // Nothing above ended the stream, showed the circle's ID or wrote the welcome to the log.
    states[1].release.notify_one();
    finish(stream).await;
    let id = ada.lock().record.circle.clone();
    for n in &n {
        assert!(!n.view().to_string().contains(&id));
        assert!(!service::list_circles(&n.base)
            .iter()
            .any(|c| c.to_string().contains(&id)));
        assert!(!service::summary_in(&n.base, "default")
            .unwrap()
            .to_string()
            .contains(&id));
    }
    let log = crate::SAID.lock().unwrap().join(
        "
",
    );
    assert!(log.contains("the admin record was updated"));
    assert!(!log.contains("Be kind") && !log.contains(&id));
    let listed = &service::list_circles(&bo.base)[0];
    assert_eq!(
        (&listed["role"], &listed["is_admin"]),
        (&json!("admin"), &json!(true))
    );
    assert_eq!(listed["pending_verify"], 0);
    tasks.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bad_document_is_dropped_and_the_work_goes_on() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    let (n, states) = circle(&mut tasks, tmp.path(), 1).await;
    let (ada, bo) = (&n[0], &n[1]);
    pair(bo, ada).await;
    wait(|| ready(bo, ada) && !bo.lock().record.governance.is_empty()).await;
    let (_, stream) = begin(bo, Provider::Codex, "hold").await;
    let held = bo.lock().record.governance.clone();
    let conn = bo.lock().runtime.live[&ada.endpoint.id()].conn.stable_id();
    // An app that sends documents nobody signed, said to be the newest.
    let mut bad = held.clone();
    let grant = bad.grant.as_mut().unwrap();
    grant.body = grant.body.replace("\"epoch\":1", "\"epoch\":900");
    {
        let mut st = ada.lock();
        st.record.governance = bad;
        st.standing.version.epoch = 900;
    }
    wait(|| ada.lock().runtime.exchange[&bo.endpoint.id()].sent_for_test() == Some(900)).await;
    sleep(Duration::from_secs(2)).await;
    assert_eq!(bo.lock().record.governance, held);
    assert!(!bo.lock().record.admin_conflict);
    assert_eq!(
        bo.lock().runtime.live[&ada.endpoint.id()].conn.stable_id(),
        conn
    );
    states[0].release.notify_one();
    finish(stream).await;
    tasks.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_older_circle_gets_an_admin_only_from_each_person() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    let mut n = vec![];
    for i in 0..3 {
        let home = tmp.path().join(i.to_string());
        n.push(node(Paths { home }, i, &mut tasks, Default::default()).await);
    }
    pair(&n[0], &n[1]).await;
    pair(&n[2], &n[1]).await;
    assert_eq!(n[1].view()["role"], "unknown");
    assert_eq!(n[1].view()["admin"], Value::Null);
    assert_eq!(n[1].view()["can"]["edit_policy"], false);
    act(&n[0], json!({"op":"admin_claim"})).await.unwrap();
    assert_eq!(n[0].view()["role"], "admin");
    act(&n[0], json!({"op":"policy_set","invites":"admins"}))
        .await
        .unwrap();
    wait(|| n[1].view()["admin"]["verified"] == "none").await;
    let v = n[1].view();
    assert_eq!(
        (&v["role"], &v["policy"]),
        (&json!("unknown"), &Value::Null)
    );
    assert_eq!(v["can"]["invite"], true, "a claim restricts nothing");
    assert!(n[1].lock().record.governance.is_empty());

    // Someone else claims it too: shown, and neither is believed.
    act(&n[2], json!({"op":"admin_claim"})).await.unwrap();
    wait(|| n[1].view()["admin_conflict"] == true).await;
    act(&n[1], json!({"op":"admin_pin","id":n[0].endpoint.id()}))
        .await
        .unwrap();
    wait(|| n[1].view()["policy"]["invites"] == "admins").await;
    let v = n[1].view();
    assert_eq!(
        (&v["admin"]["verified"], &v["role"]),
        (&json!("pinned"), &json!("member"))
    );
    assert_eq!(v["can"]["invite"], false);
    assert_eq!(n[2].view()["role"], "admin", "in its own view");
    tasks.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invitations_carry_who_runs_the_circle_and_ask_before_anything() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    let (n, _) = circle(&mut tasks, tmp.path(), 1).await;
    let (ada, bo) = (&n[0], &n[1]);
    pair(ada, bo).await;
    let set = json!({"op":"policy_set","welcome":"Be kind","invites":"admins",
        "pool":{"five_hours":111,"week":222}});
    act(ada, set).await.unwrap();
    wait(|| bo.view()["policy"]["invites"] == "admins").await;
    let code = ada.invite().await.unwrap();

    // Reading an invitation leaves no trace, and does not stop what is running.
    let home = tmp.path().join("new");
    let base = Paths { home: home.clone() };
    let args = json!({"op":"invite_preview","code":code});
    let v = service::command(&base, &args).await.unwrap();
    assert!(!home.exists());
    assert_eq!(v["name"], "Friday");
    assert_eq!(v["governance"], "verified");
    assert_eq!(
        (&v["admin"]["label"], &v["admin"]["verified"]),
        (&json!("Ada"), &json!("anchored"))
    );
    assert_eq!(v["inviter"]["role"], "admin");
    assert_eq!(v["policy"]["welcome"], "Be kind");
    assert_eq!(v["already_joined"], false);
    assert!(!v.to_string().contains(&ada.lock().record.circle));
    assert_eq!(
        service::command(&bo.base, &args).await.unwrap()["already_joined"],
        true
    );
    assert!(
        service::command(&base, &json!({"op":"invite_preview","code":"circle1_x"}))
            .await
            .is_err()
    );
    assert!(!home.exists());

    // An older app invites whatever the policy says. The person joining is told.
    let other = {
        let real = bo.lock().standing.clone();
        bo.lock().standing.policy = None;
        let code = bo.invite().await.unwrap();
        bo.lock().standing = real;
        code
    };
    let mut join = json!({"op":"join","code":other});
    let refused = service::command(&base, &join).await.unwrap_err();
    assert!(refused.contains("only its admins"), "{refused}");
    assert!(!home.join("circle.json").exists());
    join["allow_non_admin_invite"] = json!(true);
    assert_eq!(
        service::command(&base, &join).await.unwrap()["admin"]["label"],
        "Ada"
    );

    // Joining applies recommended caps only when asked to, and switches nothing on.
    for (dir, apply) in [("plain", false), ("asked", true)] {
        let base = Paths {
            home: tmp.path().join(dir),
        };
        let code = ada.invite().await.unwrap();
        let join = json!({"op":"join","code":code,"my_name":"Eve","apply_policy_pool":apply});
        let v = service::command(&base, &join).await.unwrap();
        assert_eq!(v["limits"]["five_hours"] == 111, apply);
        assert_eq!(v["providers"], json!([]));
        assert_eq!(v["peers"][0]["approved"], false);
        assert_eq!(v["peers"][0]["role"], "admin", "still to be approved");
        assert_eq!(
            (&v["joined_via"], &v["role"]),
            (&json!("invited"), &json!("member"))
        );
    }
    tasks.shutdown().await;
}

#[tokio::test]
async fn an_invitation_always_fits_an_older_app() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    let init = Init {
        name: "\"".repeat(64),
        my_name: "王".repeat(40),
        ..Default::default()
    };
    let paths = Paths {
        home: tmp.path().into(),
    };
    let n = node_in(paths, init, 0, &mut tasks, Default::default()).await;
    act(&n, json!({"op":"policy_set","welcome":"\"".repeat(280),"providers":["codex","claude","antigravity"],
        "pool":{"five_hours":1,"week":control::MAX_CAP},"member":{"five_hours":1,"week":control::MAX_CAP}}))
    .await
    .unwrap();
    let code = n.invite().await.unwrap();
    assert!(code.len() <= 4096, "{}", code.len());
    let invite = control::Invite::decode(&code).unwrap();
    assert_eq!(admin::of_invite(&invite).2, "verified");

    // What does not fit is left out, the policy first, and an invitation is still made.
    for (extra, policy, governance) in [(600, false, true), (4000, false, false)] {
        n.lock().record.governance.grant.as_mut().unwrap().body += &" ".repeat(extra);
        let code = n.invite().await.unwrap();
        assert!(code.len() <= 4096, "{}", code.len());
        let sent = control::Invite::decode(&code).unwrap().governance;
        assert_eq!(sent.is_some(), governance, "{extra}");
        assert_eq!(sent.is_some_and(|g| g.get("policy").is_some()), policy);
    }

    // v0.2.5 reads the same signed bytes and ignores what it does not know.
    #[derive(Deserialize)]
    #[allow(dead_code)]
    struct Old {
        name: String,
        circle: String,
        addr: EndpointAddr,
        expires: u64,
        nonce: String,
    }
    let data = B64.decode(&code[8..]).unwrap();
    let old: Old = serde_json::from_slice(&data[64 + 28..]).unwrap();
    assert!(old.circle.len() <= 80);
    tasks.shutdown().await;
}

/// An invitation as v0.2.5 writes it.
fn old_invite(key: &SecretKey, expires: u64) -> String {
    let invite = json!({"name":"Friday","circle":"legacy","addr":EndpointAddr::new(key.public()),
        "expires":expires,"nonce":"n"});
    let msg = [
        b"agent-relay/circle/1/invite\0".as_slice(),
        invite.to_string().as_bytes(),
    ]
    .concat();
    let sig = key.sign(&msg).to_bytes();
    format!("circle1_{}", B64.encode([sig.as_slice(), &msg].concat()))
}

#[test]
fn an_older_invitation_works_and_clocks_may_be_two_minutes_apart() {
    let key = SecretKey::generate();
    let invite = control::Invite::decode(&old_invite(&key, now() + 600)).unwrap();
    let (gov, standing, state) = admin::of_invite(&invite);
    assert!(gov.is_empty() && !standing.trusted());
    assert_eq!(state, "absent");
    assert!(control::may_join(&invite, &Value::Null).is_ok());
    for (off, ok) in [
        (-60, true),
        (-110, true),
        (-200, false),
        (700, true),
        (800, false),
    ] {
        let code = old_invite(&key, now().saturating_add_signed(off));
        assert_eq!(control::Invite::decode(&code).is_ok(), ok, "{off}");
    }
}

#[test]
fn heartbeats_work_with_v0_2_5_both_ways() {
    #[derive(Serialize, Deserialize)]
    struct Old {
        approved: bool,
        offers: Vec<Provider>,
        address: EndpointAddr,
        #[serde(default)]
        claims: Vec<AccountClaim>,
    }
    let address = EndpointAddr::new(SecretKey::generate().public());
    let old = Old {
        approved: true,
        offers: vec![Provider::Codex],
        address,
        claims: vec![],
    };
    let raw = serde_json::to_value(&old).unwrap();
    let new: mesh::Summary = serde_json::from_value(raw.clone()).unwrap();
    assert!(new.gov_have.is_none() && new.governance.is_none() && new.name.is_none());
    assert_eq!(
        serde_json::to_value(&new).unwrap(),
        raw,
        "nothing new when there is nothing to say"
    );
    let mut full = raw;
    full["name"] = json!("Ada");
    full["gov_have"] = json!({"handoffs":0,"epoch":1,"seq":1,"digest":"x"});
    full["governance"] = serde_json::to_value(Governance {
        grant: Some(Signed {
            body: "{}".into(),
            by: old.address.id,
            sig: "x".into(),
        }),
        ..Default::default()
    })
    .unwrap();
    let seen: Old = serde_json::from_value(full).unwrap();
    assert!(seen.approved && seen.offers == [Provider::Codex]);
    // The handshake itself is what it was.
    assert_eq!(json!(mesh::Hello::Connect), json!("Connect"));
    let pair = json!(mesh::Hello::Pair {
        code: "c".into(),
        addr: old.address.clone()
    });
    assert_eq!(pair, json!({"Pair":{"code":"c","addr":old.address}}));
    assert_eq!(ALPN, b"agent-relay/circle/1");
}

#[tokio::test]
async fn policy_preconditions_reject_concurrent_first_write_and_stale_revision() {
    let mut tasks = JoinSet::new();
    let tmp = tempfile::tempdir().unwrap();
    let (nodes, _) = circle(&mut tasks, tmp.path(), 0).await;
    let n = &nodes[0];
    // First publish succeeds with explicit expected_policy: null.
    n.action(&json!({
        "op": "policy_set",
        "welcome": "First",
        "pool": {"five_hours": 100000, "week": 400000},
        "invites": "admins",
        "expected_policy": null,
    }))
    .await
    .unwrap();
    // Second publish asserting expected_policy: null must fail!
    let err = n
        .action(&json!({
            "op": "policy_set",
            "welcome": "Clobber",
            "expected_policy": null,
        }))
        .await
        .unwrap_err();
    assert!(err.contains("changed elsewhere"), "{err}");

    // Clearing invites with null resets it to anyone.
    let v = n
        .action(&json!({
            "op": "policy_set",
            "invites": null,
            "expected_policy": {"epoch": 1, "seq": 1},
        }))
        .await
        .unwrap();
    assert_eq!(v["policy"]["invites"], "anyone");

    // Stale expected_revision on policy_apply is rejected.
    let stale_rev = v["revision"].as_u64().unwrap().saturating_sub(1);
    let err = n
        .action(&json!({
            "op": "policy_apply",
            "epoch": 1,
            "seq": 2,
            "pool": true,
            "member": false,
            "expected_revision": stale_rev,
        }))
        .await
        .unwrap_err();
    assert!(err.contains("changed"), "{err}");

    // Matching expected_revision succeeds.
    n.action(&json!({
        "op": "policy_apply",
        "epoch": 1,
        "seq": 2,
        "pool": true,
        "member": false,
        "expected_revision": v["revision"],
    }))
    .await
    .unwrap();
    tasks.shutdown().await;
}

#[tokio::test]
async fn joining_an_already_joined_circle_with_new_flag_is_refused() {
    let tmp_a = tempfile::tempdir().unwrap();
    let tmp_b = tempfile::tempdir().unwrap();
    let a = Paths {
        home: tmp_a.path().into(),
    };
    let b = Paths {
        home: tmp_b.path().into(),
    };
    let svc_a = service::start_circle(
        &a,
        "default",
        0,
        false,
        &json!({"op":"create","name":"Club"}),
    )
    .await
    .unwrap();
    let code = svc_a.node.action(&json!({"op":"invite"})).await.unwrap()["code"]
        .as_str()
        .unwrap()
        .to_string();
    let svc_b = service::start_circle(&b, "default", 0, false, &json!({"op":"join","code":code}))
        .await
        .unwrap();
    let code2 = svc_a.node.action(&json!({"op":"invite"})).await.unwrap()["code"]
        .as_str()
        .unwrap()
        .to_string();
    // Attempting to create a second local profile for the same circle must fail.
    let err = service::start_circle(&b, "c_second", 0, false, &json!({"op":"join","code":code2}))
        .await
        .err()
        .expect("duplicate profile join must fail");
    assert!(err.contains("already in this circle"), "{err}");
    svc_b.stop().await;
    svc_a.stop().await;
}

#[tokio::test]
async fn names_show_automatically_on_approval_and_renames_preserve_joined_name() {
    let mut tasks = JoinSet::new();
    let dir = tempfile::tempdir().unwrap();
    let ada = node_in(
        Paths {
            home: dir.path().join("a"),
        },
        Init {
            name: "Club".into(),
            my_name: "Alice".into(),
            ..Default::default()
        },
        0,
        &mut tasks,
        Default::default(),
    )
    .await;
    let code = ada.action(&json!({"op":"invite"})).await.unwrap()["code"]
        .as_str()
        .unwrap()
        .to_string();
    // Invite preview intentionally shows the founder's verified name before pairing.
    let preview = admin::preview(
        &Paths {
            home: dir.path().join("b"),
        },
        &code,
    )
    .unwrap();
    assert_eq!(preview["admin"]["label"], "Alice");
    let circle_id = ada.lock().record.circle.clone();
    let bob = node_in(
        Paths {
            home: dir.path().join("b"),
        },
        Init {
            name: "Club".into(),
            circle: Some(circle_id.clone()),
            my_name: "Bob".into(),
            ..Default::default()
        },
        1,
        &mut tasks,
        Default::default(),
    )
    .await;
    bob.action(&json!({"op":"join","code":code})).await.unwrap();

    // Before approval, heartbeat does not disclose remote_name.
    wait(|| !ada.view()["peers"].as_array().unwrap().is_empty()).await;
    assert!(ada.view()["peers"][0]["remote_name"].is_null());

    // Unilateral approval: Alice approves Bob first while Bob has NOT approved Alice yet.
    // Neither side discloses or records heartbeat names until both sides approve.
    let a_id = ada.endpoint.id().to_string();
    let b_id = bob.endpoint.id().to_string();
    let phrase_a = ada.view()["peers"][0]["phrase"]
        .as_str()
        .unwrap()
        .to_string();
    let phrase_b = bob.view()["peers"][0]["phrase"]
        .as_str()
        .unwrap()
        .to_string();
    ada.action(&json!({"op":"approve","id":b_id,"phrase":phrase_a,"label":"","may_consume":true,"may_receive_prompts":true}))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2600)).await;
    assert!(ada.view()["peers"][0]["remote_name"].is_null());
    assert!(bob.view()["peers"][0]["remote_name"].is_null());
    assert!(bob.view()["peers"][0]["joined_name"].is_null());

    // Now Bob approves Alice WITHOUT typing a local nickname (`label: ""`).
    bob.action(&json!({"op":"approve","id":a_id,"phrase":phrase_b,"label":"","may_consume":true,"may_receive_prompts":true}))
        .await
        .unwrap();

    // Both sides automatically show each other's chosen name and latch joined_name.
    wait(|| {
        ada.view()["peers"][0]["remote_name"] == "Bob"
            && bob.view()["peers"][0]["remote_name"] == "Alice"
    })
    .await;
    assert_eq!(ada.view()["my_name"], "Alice");
    assert_eq!(ada.view()["joined_name"], "Alice");
    assert_eq!(ada.view()["peers"][0]["joined_name"], "Bob");
    assert_eq!(bob.view()["peers"][0]["joined_name"], "Alice");

    // Bob edits his name: Alice automatically sees "Bobby" while joined_name stays "Bob".
    let updated = bob
        .action(&json!({"op":"my_name","my_name":"Bobby"}))
        .await
        .unwrap();
    assert_eq!(updated["my_name"], "Bobby");
    assert_eq!(updated["joined_name"], "Bob");
    wait(|| ada.view()["peers"][0]["remote_name"] == "Bobby").await;
    assert_eq!(ada.view()["peers"][0]["joined_name"], "Bob");

    // Multibyte boundary: 22 Chinese chars (66 UTF-8 bytes) and 40 Chinese chars (120 bytes) pass;
    // 41 ASCII or 41 Chinese chars fail with the 40-character message.
    let cjk22 = "王".repeat(22);
    let mb_ok = bob
        .action(&json!({"op":"my_name","my_name":cjk22}))
        .await
        .unwrap();
    assert_eq!(mb_ok["my_name"], cjk22);
    assert_eq!(mb_ok["joined_name"], "Bob");
    assert!(bob
        .action(&json!({"op":"my_name","my_name":"x".repeat(41)}))
        .await
        .unwrap_err()
        .contains("40 characters"));
    assert!(bob
        .action(&json!({"op":"my_name","my_name":"王".repeat(41)}))
        .await
        .unwrap_err()
        .contains("40 characters"));
    bob.action(&json!({"op":"my_name","my_name":"Bobby"}))
        .await
        .unwrap();

    // Alice (the founder/admin) also renames herself: Bob sees "Alice Chen" with joined_name "Alice",
    // and admin.label updates to "Alice Chen".
    let ada_updated = ada
        .action(&json!({"op":"my_name","my_name":"Alice Chen"}))
        .await
        .unwrap();
    assert_eq!(ada_updated["my_name"], "Alice Chen");
    assert_eq!(ada_updated["joined_name"], "Alice");
    assert_eq!(ada_updated["admin"]["label"], "Alice Chen");
    wait(|| bob.view()["peers"][0]["remote_name"] == "Alice Chen").await;
    assert_eq!(bob.view()["peers"][0]["joined_name"], "Alice");
    assert_eq!(bob.view()["admin"]["label"], "Alice Chen");

    // Alice changes co-admins (regrant signs root_name = "Alice Chen"), then invites Dave.
    // Dave sees "Alice Chen" on the invite preview, and after mutual approval latches Alice's
    // true original joined_name ("Alice"), NOT the regranted root_name ("Alice Chen").
    ada.action(&json!({"op":"admin_add","id":b_id}))
        .await
        .unwrap();
    let dave_code = ada.action(&json!({"op":"invite"})).await.unwrap()["code"]
        .as_str()
        .unwrap()
        .to_string();
    let dave_preview = admin::preview(
        &Paths {
            home: dir.path().join("d"),
        },
        &dave_code,
    )
    .unwrap();
    assert_eq!(dave_preview["admin"]["label"], "Alice Chen");
    let dave = node_in(
        Paths {
            home: dir.path().join("d"),
        },
        Init {
            name: "Club".into(),
            circle: Some(circle_id),
            my_name: "Dave".into(),
            ..Default::default()
        },
        3,
        &mut tasks,
        Default::default(),
    )
    .await;
    dave.action(&json!({"op":"join","code":dave_code}))
        .await
        .unwrap();
    let d_id = dave.endpoint.id().to_string();
    wait(|| {
        ada.view()["peers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == d_id)
    })
    .await;
    let phrase_ad = ada.view()["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == d_id)
        .unwrap()["phrase"]
        .as_str()
        .unwrap()
        .to_string();
    let phrase_da = dave.view()["peers"][0]["phrase"]
        .as_str()
        .unwrap()
        .to_string();
    ada.action(&json!({"op":"approve","id":d_id,"phrase":phrase_ad,"label":"","may_consume":true,"may_receive_prompts":true}))
        .await
        .unwrap();
    dave.action(&json!({"op":"approve","id":a_id,"phrase":phrase_da,"label":"","may_consume":true,"may_receive_prompts":true}))
        .await
        .unwrap();
    wait(|| dave.view()["peers"][0]["remote_name"] == "Alice Chen").await;
    assert_eq!(dave.view()["peers"][0]["joined_name"], "Alice");

    // An existing unnamed user setting their name for the first time latches joined_name to that
    // first name, and a later edit preserves it.
    let carol = node_in(
        Paths {
            home: dir.path().join("c"),
        },
        Init {
            name: "Legacy".into(),
            my_name: String::new(),
            ..Default::default()
        },
        2,
        &mut tasks,
        Default::default(),
    )
    .await;
    assert_eq!(carol.view()["my_name"], "");
    assert_eq!(carol.view()["joined_name"], "");
    let first = carol
        .action(&json!({"op":"my_name","my_name":"Carol"}))
        .await
        .unwrap();
    assert_eq!(first["my_name"], "Carol");
    assert_eq!(first["joined_name"], "Carol");
    let renamed = carol
        .action(&json!({"op":"my_name","my_name":"Caroline"}))
        .await
        .unwrap();
    assert_eq!(renamed["my_name"], "Caroline");
    assert_eq!(renamed["joined_name"], "Carol");

    tasks.shutdown().await;
}
