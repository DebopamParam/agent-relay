//! The signed documents on their own. `circle/tests/governance.rs` sends them between friends.
use super::*;

fn key(n: u8) -> SecretKey {
    SecretKey::from_bytes(&[n; 32])
}
fn id(n: u8) -> EndpointId {
    key(n).public()
}
/// A circle founded by key 1.
fn circle() -> String {
    new_circle(&id(1))
}
fn grant(k: u8, circle: &str, epoch: u64, admins: &[u8]) -> Signed {
    let doc = Grant {
        circle: circle_tag(circle),
        epoch,
        root: id(k),
        root_name: "Ada".into(),
        admins: admins.iter().map(|n| id(*n)).collect(),
    };
    sign(&key(k), GRANT_DOMAIN, &doc).unwrap()
}
fn policy(k: u8, circle: &str, epoch: u64, seq: u64, welcome: &str) -> Signed {
    let doc = Policy {
        circle: circle_tag(circle),
        epoch,
        seq,
        welcome: welcome.into(),
        ..Default::default()
    };
    sign(&key(k), POLICY_DOMAIN, &doc).unwrap()
}
fn handoff(from: u8, to: u8, n: u32, circle: &str) -> Signed {
    let doc = Handoff {
        circle: circle_tag(circle),
        n,
        from: id(from),
        to: id(to),
    };
    sign(&key(from), HANDOFF_DOMAIN, &doc).unwrap()
}
fn gov(handoffs: Vec<Signed>, grant: Option<Signed>, policy: Option<Signed>) -> Governance {
    Governance {
        handoffs,
        grant,
        policy,
    }
}
fn merged(circle: &str, held: &Governance, incoming: &Governance) -> Merge {
    let standing = verify(circle, None, held).unwrap_or_default();
    merge(circle, None, (held, &standing), incoming)
}

#[test]
fn the_circle_id_commits_to_its_founder() {
    let c = circle();
    assert_eq!(c.len(), 58);
    assert!(c.len() <= 80, "the longest ID a v0.2.5 app takes");
    assert!(anchored(&c));
    assert!(founded_by(&c, &id(1)));
    assert!(!founded_by(&c, &id(2)), "another key");
    assert_ne!(c, circle(), "random");

    // Any change to the random part or the commitment breaks it.
    for at in [5, 40] {
        let mut other = c.clone().into_bytes();
        other[at] = if other[at] == b'A' { b'B' } else { b'A' };
        assert!(!founded_by(&String::from_utf8(other).unwrap(), &id(1)));
    }
    for bad in [
        "",
        "c2_",
        "test-circle",
        &c[..57],
        &format!("{c}A"),
        &c.replacen("c2_", "c3_", 1),
        &format!("c2_{}", "é".repeat(27)),
        &format!("c2_{}", "!".repeat(55)),
    ] {
        assert!(!anchored(bad), "{bad}");
        assert!(!founded_by(bad, &id(1)));
    }
    assert!(!circle_tag(&c).contains(&c[3..20]));
}

#[test]
fn only_exact_documents_of_this_circle_by_the_right_key_count() {
    let c = circle();
    let ok = gov(
        vec![],
        Some(grant(1, &c, 1, &[2])),
        Some(policy(2, &c, 1, 1, "Hi")),
    );
    let s = verify(&c, None, &ok).expect("valid");
    assert_eq!(s.role(&id(1)), "admin");
    assert_eq!(s.role(&id(2)), "co_admin");
    assert_eq!(s.role(&id(3)), "member");
    assert_eq!(s.trust, Trust::Anchored);
    assert_eq!(s.root_name, "Ada");
    assert_eq!(s.policy.unwrap().0.welcome, "Hi");

    let refused = |g: Governance, why: &str| assert!(verify(&c, None, &g).is_none(), "{why}");
    refused(gov(vec![], Some(grant(2, &c, 1, &[])), None), "not founder");
    refused(
        gov(vec![], Some(grant(1, &circle(), 1, &[])), None),
        "another circle's",
    );
    refused(gov(vec![], None, ok.policy.clone()), "policy, no grant");
    let by = |p| gov(vec![], ok.grant.clone(), Some(p));
    refused(by(policy(3, &c, 1, 1, "Hi")), "by a member");
    refused(by(policy(1, &c, 2, 1, "Hi")), "of another epoch");
    refused(by(policy(1, &c, 1, 0, "Hi")), "seq 0");
    refused(by(policy(1, &c, 1, MAX_COUNTER + 1, "Hi")), "seq too high");
    refused(by(ok.grant.clone().unwrap()), "a grant as a policy");
    assert!(verify(&c, None, &by(policy(1, &c, 1, MAX_COUNTER, "Hi"))).is_some());

    // Edited after signing, in each of its parts.
    let g = ok.grant.clone().unwrap();
    let edited = |s: Signed| gov(vec![], Some(s), None);
    let body = g.body.replace("Ada", "Eve");
    assert_ne!(body, g.body);
    refused(edited(Signed { body, ..g.clone() }), "body");
    refused(
        edited(Signed {
            by: id(2),
            ..g.clone()
        }),
        "signer",
    );
    refused(
        edited(Signed {
            sig: "AAAA".into(),
            ..g.clone()
        }),
        "signature",
    );
    // Signed for one kind of document, and shown as another.
    let doc: Grant = serde_json::from_str(&g.body).unwrap();
    let wrong = sign(&key(1), HANDOFF_DOMAIN, &doc).unwrap();
    refused(edited(wrong), "domain");

    for admins in [&[2, 3, 4, 5][..], &[2, 2], &[1]] {
        refused(gov(vec![], Some(grant(1, &c, 1, admins)), None), "admins");
    }
    refused(gov(vec![], Some(grant(1, &c, 0, &[])), None), "epoch 0");
    let huge = Signed {
        body: "x".repeat(MAX_BODY + 1),
        ..g
    };
    refused(edited(huge), "too long");
}

#[test]
fn the_role_passes_only_along_an_unbroken_chain() {
    let c = circle();
    let chain = vec![handoff(1, 2, 1, &c), handoff(2, 3, 2, &c)];
    let pending = verify(&c, None, &gov(chain.clone(), None, None)).unwrap();
    assert_eq!(pending.root, Some(id(3)));
    assert!(pending.transfer_pending());
    let done = gov(chain.clone(), Some(grant(3, &c, 9, &[1])), None);
    let s = verify(&c, None, &done).unwrap();
    assert_eq!(s.role(&id(3)), "admin");
    assert_eq!(s.role(&id(1)), "co_admin");
    assert_eq!(s.role(&id(2)), "member");
    assert!(!s.transfer_pending());

    let refused = |chain: Vec<Signed>, by| verify(&c, None, &gov(chain, by, None)).is_none();
    assert!(refused(vec![chain[1].clone()], None), "no beginning");
    assert!(refused(vec![chain[1].clone(), chain[0].clone()], None));
    assert!(refused(vec![chain[0].clone(), handoff(1, 3, 2, &c)], None));
    assert!(refused(vec![handoff(1, 1, 1, &c)], None), "to itself");
    assert!(refused(vec![handoff(1, 2, 2, &c)], None), "misnumbered");
    assert!(
        refused(chain.clone(), Some(grant(1, &c, 99, &[]))),
        "a former admin's grant"
    );
    let long: Vec<_> = (0..5u8)
        .map(|i| handoff(i + 1, i + 2, i as u32 + 1, &c))
        .collect();
    assert!(!refused(long[..MAX_HANDOFFS].to_vec(), None));
    assert!(refused(long, None), "too long");

    // Once handed over, nothing the old admin signs moves the circle back.
    let old = gov(vec![], Some(grant(1, &c, 1000, &[])), None);
    assert_eq!(merged(&c, &done, &old), Merge::Nothing);
    assert_eq!(merged(&c, &old, &done), Merge::Newer);
    // Two handoffs of the same step: neither is preferred.
    let fork = gov(vec![handoff(1, 4, 1, &c)], Some(grant(4, &c, 1, &[])), None);
    assert_eq!(merged(&c, &done, &fork), Merge::Conflict);
    assert_eq!(merged(&c, &fork, &done), Merge::Conflict);
}

#[test]
fn newer_documents_win_and_equal_ones_that_differ_never_apply() {
    let c = circle();
    let at = |epoch, seq, text: &str| {
        gov(
            vec![],
            Some(grant(1, &c, epoch, &[2])),
            Some(policy(2, &c, epoch, seq, text)),
        )
    };
    let held = at(3, 5, "A");
    assert_eq!(merged(&c, &held, &held), Merge::Nothing);
    assert_eq!(merged(&c, &held, &at(3, 6, "B")), Merge::Newer);
    assert_eq!(merged(&c, &held, &at(3, 4, "B")), Merge::Nothing, "old seq");
    assert_eq!(
        merged(&c, &held, &at(2, 99, "B")),
        Merge::Nothing,
        "old epoch"
    );
    assert_eq!(merged(&c, &held, &at(3, 5, "B")), Merge::Conflict);
    assert_eq!(merged(&c, &held, &at(4, 1, "B")), Merge::Newer);
    let other = gov(vec![], Some(grant(1, &c, 3, &[4])), None);
    assert_eq!(merged(&c, &held, &other), Merge::Conflict, "two grants");
    let bad = gov(vec![], Some(grant(2, &c, 9, &[])), None);
    assert_eq!(merged(&c, &held, &bad), Merge::Invalid);
    assert_eq!(merged(&c, &Governance::default(), &held), Merge::Newer);

    // A co-admin who was removed can sign any seq of the epoch that ended, and it is refused.
    let after = gov(vec![], Some(grant(1, &c, 4, &[])), None);
    let late = gov(
        vec![],
        after.grant.clone(),
        Some(policy(2, &c, 4, 1, "Mine")),
    );
    assert_eq!(merged(&c, &after, &late), Merge::Invalid);
    assert_eq!(
        merged(&c, &after, &at(3, MAX_COUNTER, "Mine")),
        Merge::Nothing
    );
    // Taking a co-admin out signs the policy again, so theirs is gone with them.
    let next = regrant(
        &key(1),
        &c,
        vec![],
        4,
        "Ada",
        vec![],
        verify(&c, None, &held).unwrap().policy.map(|p| p.0),
    )
    .unwrap();
    let (p, by) = verify(&c, None, &next).unwrap().policy.unwrap();
    assert_eq!((p.welcome.as_str(), p.epoch, p.seq, by), ("A", 4, 1, id(1)));
}

#[test]
fn an_older_circle_trusts_only_the_key_a_person_pinned() {
    let c = "legacy-circle";
    let g = gov(vec![], Some(grant(1, c, 1, &[2])), None);
    let s = verify(c, None, &g).unwrap();
    assert!(!s.trusted());
    assert_eq!(s.role(&id(1)), "unknown");
    assert!(!s.is_admin(&id(1)));
    let s = verify(c, Some(id(1)), &g).unwrap();
    assert_eq!((s.trust, s.role(&id(1))), (Trust::Pinned, "admin"));
    assert!(verify(c, Some(id(3)), &g).is_none());
}

#[test]
fn untrusted_text_is_shown_safely() {
    assert_eq!(
        clean_text(" a\u{202E}b\u{2066}c\u{200B}\0\u{7}d\ne\u{E0041}\u{FEFF} "),
        "abcd e"
    );
    assert_eq!(clean_text("Zoë 👋 مرحبا"), "Zoë 👋 مرحبا");
    // Markup is text. The window draws it as text.
    let html = "<img src=x onerror=alert(1)> https://evil.example";
    assert_eq!(clean_text(html), html);
    assert_eq!(clean_name("\u{202E}\u{200B}"), "");
    assert_eq!(clean_name(&"x".repeat(65)), "");
    assert_eq!(clean_name(&"王".repeat(64)), "王".repeat(64));
    assert_eq!(clean_name(&"王".repeat(65)), "");
    assert_eq!(clean_person_name("\u{202E}\u{200B}"), "");
    assert_eq!(clean_person_name(&"x".repeat(40)), "x".repeat(40));
    assert_eq!(clean_person_name(&"x".repeat(41)), "");
    // 22 CJK characters = 66 UTF-8 bytes (fits 40-char limit; previously rejected at 64 bytes).
    assert_eq!(clean_person_name(&"王".repeat(22)), "王".repeat(22));
    assert_eq!(clean_person_name(&"王".repeat(40)), "王".repeat(40));
    assert_eq!(clean_person_name(&"王".repeat(41)), "");
    assert_eq!(clean_person_name(&"🎉".repeat(40)), "🎉".repeat(40));
    assert_eq!(clean_person_name(&"🎉".repeat(41)), "");

    // Even a policy signed by an app that does not clean is cleaned here.
    let c = circle();
    let mut p = Policy {
        circle: circle_tag(&c),
        epoch: 1,
        seq: 1,
        welcome: format!("\u{202E}hi{}", "x".repeat(600)),
        pool: Some(CapHint {
            five_hours: 9,
            week: 1,
        }),
        member: Some(CapHint {
            five_hours: 1,
            week: control::MAX_CAP + 1,
        }),
        providers: vec!["codex".into(), "evil".into(), "codex".into()],
        ..Default::default()
    };
    let read = |p: &Policy| {
        let signed = sign(&key(1), POLICY_DOMAIN, p).unwrap();
        let g = gov(vec![], Some(grant(1, &c, 1, &[])), Some(signed));
        verify(&c, None, &g).unwrap().policy.unwrap().0
    };
    let shown = read(&p);
    assert!(shown.welcome.starts_with("hix"));
    assert_eq!(shown.welcome.chars().count(), WELCOME_CHARS);
    assert_eq!((shown.pool, shown.member), (None, None));
    assert_eq!(shown.providers, ["codex"]);
    p.welcome = "🎉".repeat(200);
    assert!(read(&p).welcome.len() <= WELCOME_BYTES);

    // A rule from a newer app is not an error, and restricts nothing.
    let rule: InviteRule = serde_json::from_value(json!("moderators")).unwrap();
    assert_eq!(rule, InviteRule::Unknown);
}

#[test]
fn a_policy_edit_keeps_what_it_does_not_name() {
    let old = Policy {
        welcome: "Hi".into(),
        pool: Some(CapHint {
            five_hours: 1,
            week: 2,
        }),
        ..Default::default()
    };
    let p = edited(old.clone(), &json!({"member":{"five_hours":3,"week":4}})).unwrap();
    assert_eq!(p.welcome, "Hi");
    assert_eq!(p.pool, old.pool);
    assert_eq!(p.member.unwrap().week, 4);
    let p = edited(old.clone(), &json!({"pool":null,"welcome":null})).unwrap();
    assert_eq!((p.pool, p.welcome.as_str()), (None, ""));
    for bad in [
        json!({"welcome":"x".repeat(281)}),
        json!({"welcome":"🎉".repeat(141)}),
        json!({"welcome":7}),
        json!({"pool":{"five_hours":5,"week":4}}),
        json!({"member":{"five_hours":5,"week":control::MAX_CAP + 1}}),
        json!({"providers":["gemini"]}),
        json!({"invites":"unknown"}),
    ] {
        assert!(edited(old.clone(), &bad).is_err(), "{bad}");
    }
}

fn record(circle: String) -> Record {
    serde_json::from_value(json!({
        "name":"Friday", "circle":circle, "id":id(1), "peers":{}, "providers":[],
        "limits":{"five_hours":1,"week":2,"slots":0}, "ledger":admission::Ledger::default(),
    }))
    .expect("a circle.json of v0.2.5")
}

#[test]
fn damaged_admin_data_never_makes_the_circle_unreadable() {
    let r = record(circle());
    assert_eq!(r.settings_revision, 0);
    assert_eq!(r.standing().role(&id(1)), "admin", "recognised by its key");
    let mut saved = serde_json::to_value(&r).unwrap();
    for field in [
        "governance",
        "admin_pin",
        "admin_conflict",
        "policy_ack",
        "joined_via",
        "created_at",
        "my_name",
    ] {
        saved[field] = json!([{"x": 1}]);
    }
    let r: Record = serde_json::from_value(saved).expect("still loads");
    assert!(r.governance.is_empty() && r.admin_pin.is_none() && !r.admin_conflict);

    // Edited on disk: what does not verify is nobody's claim.
    let c = circle();
    let mut r = record(c.clone());
    r.governance = gov(vec![], Some(grant(2, &c, 1, &[])), None);
    assert_eq!(r.standing().role(&id(2)), "member");
    assert_eq!(record("older".into()).standing().role(&id(1)), "unknown");
}

#[test]
fn the_view_names_no_circle_id() {
    let c = circle();
    let mut r = record(c.clone());
    r.governance = gov(
        vec![],
        Some(grant(1, &c, 1, &[2])),
        Some(policy(2, &c, 1, 1, "Hi")),
    );
    let s = r.standing();
    let v = fields(&r, &s, &Claims::new(), |_| false);
    assert!(!v.to_string().contains(&c));
    assert!(!v.to_string().contains(&circle_tag(&c)));
    assert_eq!(v["role"], "admin");
    assert_eq!(v["admin"]["is_me"], true);
    assert_eq!(v["admin"]["online"], true);
    assert_eq!(v["admins"][0]["paired"], false);
    assert_eq!(v["policy"]["signed_by"], json!(id(2)));
    assert_eq!(v["policy_unseen"], true);
    assert_eq!(
        v["can"],
        json!({"invite":true,"edit_policy":true,"manage_admins":true})
    );
}
