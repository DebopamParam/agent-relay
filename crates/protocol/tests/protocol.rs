//! Handshake, framing, messages and versions.

use protocol::frame::{self, ID_LEN, MAX_BODY};
use protocol::handshake::{
    self, new_nonce, nonce_b64, parse_nonce, verify_hello, verify_join, HandshakeError,
};
use protocol::messages::{Alerts, AskOutcome, JoinRequest, Role, Usage, MAX_CONTROL};
use protocol::version::Enforce;
use protocol::*;
use provider::{Meta, Provider};

const NOW: i64 = 1_800_000_000;

// --- handshake -------------------------------------------------------------------------

#[test]
fn hello_signature_verifies() {
    let key = DeviceKey::generate();
    let nonce = new_nonce();
    let sig = key.sign_hello(&nonce, "dev_1", NOW);
    assert_eq!(
        verify_hello(&key.public(), &nonce, "dev_1", NOW, &sig, NOW),
        Ok(())
    );
}

#[test]
fn hello_with_a_bad_signature_is_refused() {
    let key = DeviceKey::generate();
    let other = DeviceKey::generate();
    let nonce = new_nonce();
    let sig = key.sign_hello(&nonce, "dev_1", NOW);
    // another key
    assert_eq!(
        verify_hello(&other.public(), &nonce, "dev_1", NOW, &sig, NOW),
        Err(HandshakeError::BadSignature)
    );
    // another nonce (a replayed hello), device or time
    assert_eq!(
        verify_hello(&key.public(), &new_nonce(), "dev_1", NOW, &sig, NOW),
        Err(HandshakeError::BadSignature)
    );
    assert_eq!(
        verify_hello(&key.public(), &nonce, "dev_2", NOW, &sig, NOW),
        Err(HandshakeError::BadSignature)
    );
    assert_eq!(
        verify_hello(&key.public(), &nonce, "dev_1", NOW + 1, &sig, NOW),
        Err(HandshakeError::BadSignature)
    );
    // a flipped bit
    let mut raw = base64_decode(&sig);
    raw[10] ^= 1;
    assert_eq!(
        verify_hello(
            &key.public(),
            &nonce,
            "dev_1",
            NOW,
            &base64_encode(&raw),
            NOW
        ),
        Err(HandshakeError::BadSignature)
    );
    // not a signature at all
    assert_eq!(
        verify_hello(&key.public(), &nonce, "dev_1", NOW, "nope", NOW),
        Err(HandshakeError::MalformedSignature)
    );
    assert_eq!(
        verify_hello(
            &key.public(),
            &nonce,
            "dev_1",
            NOW,
            &base64_encode(&[0; 63]),
            NOW
        ),
        Err(HandshakeError::MalformedSignature)
    );
}

#[test]
fn hello_clock_skew_of_300_seconds_is_the_limit() {
    let key = DeviceKey::generate();
    let nonce = new_nonce();
    for (time, ok) in [
        (NOW - 300, true),
        (NOW + 300, true),
        (NOW - 301, false),
        (NOW + 301, false),
    ] {
        let sig = key.sign_hello(&nonce, "dev_1", time);
        let got = verify_hello(&key.public(), &nonce, "dev_1", time, &sig, NOW);
        assert_eq!(got.is_ok(), ok, "{time}");
        if !ok {
            assert_eq!(got, Err(HandshakeError::Skew(301)));
        }
    }
    // extreme times do not overflow
    let sig = key.sign_hello(&nonce, "dev_1", i64::MIN);
    assert!(matches!(
        verify_hello(&key.public(), &nonce, "dev_1", i64::MIN, &sig, NOW),
        Err(HandshakeError::Skew(_))
    ));
}

#[test]
fn hello_message_layout() {
    let nonce = [7u8; 32];
    let m = handshake::hello_message(&nonce, "dev", 1);
    let mut want = b"relay-v2-hello".to_vec();
    want.extend_from_slice(&nonce);
    want.extend_from_slice(b"dev");
    want.extend_from_slice(&1i64.to_be_bytes());
    assert_eq!(m, want);
}

#[test]
fn nonce_round_trip() {
    let n = new_nonce();
    assert_eq!(parse_nonce(&nonce_b64(&n)), Ok(n));
    assert_eq!(
        parse_nonce(&base64_encode(&[1; 31])),
        Err(HandshakeError::BadNonce)
    );
    assert_ne!(new_nonce(), new_nonce());
}

#[test]
fn join_proof_binds_key_and_invite() {
    let key = DeviceKey::generate();
    let proof = key.sign_join("inv_abc");
    assert_eq!(
        verify_join("inv_abc", &key.public_b64(), &proof),
        Ok(key.public())
    );
    assert_eq!(
        verify_join("inv_other", &key.public_b64(), &proof),
        Err(HandshakeError::BadSignature)
    );
    let other = DeviceKey::generate();
    assert_eq!(
        verify_join("inv_abc", &other.public_b64(), &proof),
        Err(HandshakeError::BadSignature)
    );
    assert_eq!(
        verify_join("inv_abc", "short", &proof),
        Err(HandshakeError::BadKey)
    );
    // the identity point is a weak key
    let mut ident = [0u8; 32];
    ident[0] = 1;
    assert_eq!(
        verify_join("inv_abc", &base64_encode(&ident), &proof),
        Err(HandshakeError::BadKey)
    );
}

#[test]
fn join_request_checks_caps_then_proof() {
    let key = DeviceKey::generate();
    let req = JoinRequest {
        invite: "inv_abc".into(),
        public_key: key.public_b64(),
        proof: key.sign_join("inv_abc"),
        name: "Ada's laptop".into(),
    };
    assert_eq!(req.verify().unwrap(), key.public());
    let debug = format!("{req:?}");
    assert!(!debug.contains("inv_abc"), "{debug}");
    let bad = JoinRequest {
        name: "x\ny".into(),
        ..req.clone()
    };
    assert!(bad.verify().is_err());
    let bad = JoinRequest {
        invite: "i".repeat(200),
        ..req
    };
    assert!(bad.verify().is_err());
}

#[test]
fn device_key_debug_hides_the_secret() {
    let key = DeviceKey::generate();
    let restored = DeviceKey::from_bytes(&key.secret_bytes());
    assert_eq!(restored.public(), key.public());
    let debug = format!("{key:?}");
    assert!(debug.contains(&key.public_b64()));
    assert!(!debug.contains(&base64_encode(&key.secret_bytes())));
}

// --- framing ---------------------------------------------------------------------------

#[test]
fn framing_round_trip() {
    let id = RequestId::random();
    let body: Vec<u8> = (0..(MAX_CHUNK * 2 + 123))
        .map(|i| (i % 251) as u8)
        .collect();
    let frames = frame::split(id, &body);
    assert_eq!(frames.len(), 3);
    assert!(frames.iter().all(|f| f.len() <= MAX_FRAME));
    assert_eq!(frames[0].len(), MAX_FRAME);
    let mut asm = BodyAssembler::new(id, body.len() as u64).unwrap();
    let mut out = None;
    for (i, f) in frames.iter().enumerate() {
        out = asm.push(f).unwrap();
        assert_eq!(out.is_some(), i == frames.len() - 1);
    }
    assert_eq!(out.unwrap(), body);
}

#[test]
fn an_empty_body_is_no_frames() {
    let id = RequestId::random();
    assert!(frame::split(id, b"").is_empty());
    assert!(BodyAssembler::new(id, 0).unwrap().is_complete());
}

#[test]
fn frame_size_cap() {
    let id = RequestId::random();
    assert!(frame::encode(id, &vec![0; MAX_CHUNK]).is_ok());
    assert_eq!(
        frame::encode(id, &vec![0; MAX_CHUNK + 1]),
        Err(FrameError::TooLarge(MAX_FRAME + 1))
    );
    assert_eq!(frame::encode(id, b""), Err(FrameError::Empty));
    assert_eq!(
        frame::decode(&vec![0; MAX_FRAME + 1]),
        Err(FrameError::TooLarge(MAX_FRAME + 1))
    );
    assert_eq!(frame::decode(&[0; ID_LEN - 1]), Err(FrameError::Short));
    assert_eq!(frame::decode(&[0; ID_LEN]), Err(FrameError::Empty));
    let encoded = frame::encode(id, b"abc").unwrap();
    let (got, chunk) = frame::decode(&encoded).unwrap();
    assert_eq!((got, chunk), (id, &b"abc"[..]));
}

#[test]
fn body_assembly_refuses_more_than_announced_and_other_requests() {
    let id = RequestId::random();
    assert_eq!(
        BodyAssembler::new(id, MAX_BODY as u64 + 1).unwrap_err(),
        FrameError::BodyTooLarge(MAX_BODY + 1)
    );
    assert!(BodyAssembler::new(id, MAX_BODY as u64).is_ok());
    let mut asm = BodyAssembler::new(id, 4).unwrap();
    assert_eq!(
        asm.push(&frame::encode(RequestId::random(), b"ab").unwrap()),
        Err(FrameError::WrongRequest)
    );
    assert_eq!(asm.push(&frame::encode(id, b"ab").unwrap()), Ok(None));
    assert_eq!(
        asm.push(&frame::encode(id, b"cde").unwrap()),
        Err(FrameError::Overflow)
    );
    assert_eq!(
        asm.push(&frame::encode(id, b"cd").unwrap()),
        Ok(Some(b"abcd".to_vec()))
    );
}

// --- messages --------------------------------------------------------------------------

fn round_trip(msg: Control) {
    let text = msg.encode();
    assert_eq!(Control::decode(&text).unwrap(), msg, "{text}");
}

#[test]
fn every_message_round_trips() {
    let id = RequestId::random();
    let meta: Meta = [("content-type".to_string(), "text/event-stream".to_string())].into();
    for msg in [
        Control::Challenge {
            nonce: nonce_b64(&new_nonce()),
            time: NOW,
            min_version: Some("2.1.0".into()),
            deadline: Some(NOW + 86400),
        },
        Control::Hello {
            device_id: "dev_1".into(),
            version: "2.0.0".into(),
            os: "linux".into(),
            time: NOW,
            signature: "c2ln".into(),
        },
        Control::Welcome {
            hosted_access: None,
            person: "Ada".into(),
            roles: vec![Role::Shares, Role::Uses],
            shares: serde_json::json!({"codex": {"5h": 20}}),
            policy: serde_json::json!({"account_ceiling": 90}),
            warning: None,
            errors: true,
            alerts: Some(Alerts {
                slack: true,
                allowed: true,
                next_at: Some(NOW + 3600),
                muted: false,
                muted_until: None,
            }),
            providers: vec!["codex".into(), "claude".into(), "antigravity".into()],
        },
        Control::Refused {
            reason: "unknown_device".into(),
        },
        Control::UpgradeRequired {
            min_version: "2.1.0".into(),
        },
        Control::Status {
            logins: vec![Provider::Claude, Provider::Codex],
            slots: 2,
            owner: serde_json::json!({"paused": []}),
            version: "2.0.0".into(),
            share: true,
            renew_failed: vec![Provider::Claude],
            pool: true,
            accounts: Vec::new(),
        },
        Control::Ack { id, bytes: 4096 },
        Control::Req {
            id,
            provider: Provider::Claude,
            path: "/v1/messages".into(),
            query: "beta=true".into(),
            headers: vec![("x-app".into(), "cli".into())],
            body_len: 10,
            rid: Some("req_0123456789abcdef".into()),
        },
        Control::Job {
            account: None,
            id,
            provider: Provider::Codex,
            path: "/responses".into(),
            headers: vec![],
            body_len: 0,
            rid: None,
        },
        Control::ResHead {
            id,
            status: 200,
            meta,
        },
        Control::ResEnd {
            id,
            usage: Usage {
                input: 1,
                cached: 2,
                output: 3,
            },
            first_byte_ms: Some(40),
        },
        Control::ResAbort {
            id,
            reason: "upstream_broke".into(),
        },
        Control::Cancel {
            id,
            reason: "client_gone".into(),
        },
        Control::DonorView {
            accounts: Default::default(),
            view: serde_json::json!({"state": "ready"}),
        },
        Control::Notice {
            kind: NoticeKind::ComeOnline,
            text: "Please come online".into(),
        },
        Control::LogsRequest {
            upload_id: "up_1".into(),
            token: "lgt_abc".into(),
        },
        Control::LogsOffer {},
        Control::ErrorReport {
            event: serde_json::json!({"message": "boom", "tags": {"request_id": "req_0123456789abcdef"}}),
        },
        Control::AskDonors {},
        Control::AskDonorsResult {
            outcome: AskOutcome::Cooldown,
            retry_at: Some(NOW + 43200),
            muted_until: None,
        },
        Control::AskDonorsResult {
            outcome: AskOutcome::Muted,
            retry_at: None,
            muted_until: None,
        },
        Control::Notice {
            kind: NoticeKind::LoginNotRenewed,
            text: "The Claude login could not be renewed.".into(),
        },
    ] {
        round_trip(msg);
    }
}

/// The Slack alert frames on the wire, as docs/API.md shows them; a welcome without
/// `alerts` (a gateway before M9) leaves them None, so the app hides its button.
#[test]
fn slack_alert_frames_have_their_documented_shape() {
    assert_eq!(Control::AskDonors {}.encode(), r#"{"type":"ask_donors"}"#);
    let r = Control::AskDonorsResult {
        outcome: AskOutcome::NotSetUp,
        retry_at: None,
        muted_until: None,
    };
    assert_eq!(
        r.encode(),
        r#"{"type":"ask_donors_result","outcome":"not_set_up"}"#
    );
    let text = r#"{"type":"ask_donors_result","outcome":"cooldown","retry_at":1793500000}"#;
    assert_eq!(
        Control::decode(text).unwrap(),
        Control::AskDonorsResult {
            outcome: AskOutcome::Cooldown,
            retry_at: Some(1_793_500_000),
            muted_until: None
        }
    );
    let old = r#"{"type":"welcome","person":"Ada","roles":["uses"]}"#;
    assert!(matches!(
        Control::decode(old),
        Ok(Control::Welcome { alerts: None, .. })
    ));
    let new = r#"{"type":"welcome","person":"Ada","roles":["uses"],"alerts":{"slack":true,"allowed":true,"muted":true}}"#;
    let Ok(Control::Welcome {
        alerts: Some(a), ..
    }) = Control::decode(new)
    else {
        panic!("alerts did not decode");
    };
    assert!(a.slack && a.allowed && a.muted && a.muted_until.is_none() && a.next_at.is_none());
    assert!(Control::decode(r#"{"type":"ask_donors_result","outcome":"maybe"}"#).is_err());
}

use protocol::messages::NoticeKind;

#[test]
fn messages_have_a_type_tag_and_ignore_unknown_fields() {
    let text =
        r#"{"type":"cancel","id":"00112233445566778899aabbccddeeff","reason":"x","later":1}"#;
    let msg = Control::decode(text).unwrap();
    assert_eq!(msg.kind(), "cancel");
    assert!(Control::decode(r#"{"type":"launch","id":"x"}"#).is_err());
    assert!(Control::decode(r#"{"id":"00112233445566778899aabbccddeeff","reason":"x"}"#).is_err());
}

#[test]
fn bounds_are_checked_on_decode() {
    let id = RequestId::random();
    let status = |slots: u32| Control::Status {
        logins: vec![],
        slots,
        owner: serde_json::Value::Null,
        version: "2.0.0".into(),
        share: false,
        renew_failed: vec![],
        pool: false,
        accounts: Vec::new(),
    };
    assert!(Control::decode(&status(64).encode()).is_ok());
    assert_eq!(
        Control::decode(&status(65).encode()),
        Err(MessageError::Bounds("slots"))
    );
    assert_eq!(
        Control::decode(&status(0).encode()),
        Err(MessageError::Bounds("slots"))
    );
    let req = |path: &str, value: &str, body_len: u64| Control::Req {
        id,
        provider: Provider::Codex,
        path: path.into(),
        query: String::new(),
        headers: vec![("originator".into(), value.into())],
        body_len,
        rid: None,
    };
    assert!(Control::decode(&req("/responses", "codex_exec", 1).encode()).is_ok());
    assert_eq!(
        Control::decode(&req("responses", "a", 1).encode()),
        Err(MessageError::Bounds("path"))
    );
    assert_eq!(
        Control::decode(&req("/responses?x=1", "a", 1).encode()),
        Err(MessageError::Bounds("path"))
    );
    assert_eq!(
        Control::decode(&req("/responses", "a\tb", 1).encode()),
        Err(MessageError::Bounds("headers"))
    );
    assert_eq!(
        Control::decode(&req("/responses", "a", MAX_BODY as u64 + 1).encode()),
        Err(MessageError::Bounds("body_len"))
    );
    let mut bad_rid = req("/responses", "a", 1);
    if let Control::Req { rid, .. } = &mut bad_rid {
        *rid = Some("req_NOT-HEX".into());
    }
    assert_eq!(
        Control::decode(&bad_rid.encode()),
        Err(MessageError::Bounds("rid"))
    );
    assert_eq!(
        Control::decode(r#"{"type":"error_report","event":[1]}"#),
        Err(MessageError::Bounds("event"))
    );
    // An older app's welcome (no `errors`) still decodes.
    let old = r#"{"type":"welcome","person":"Ada","roles":["uses"]}"#;
    assert!(matches!(
        Control::decode(old),
        Ok(Control::Welcome { errors: false, .. })
    ));
    let big = format!(
        r#"{{"type":"refused","reason":"{}"}}"#,
        "x".repeat(MAX_CONTROL)
    );
    assert!(matches!(
        Control::decode(&big),
        Err(MessageError::TooLarge(_))
    ));
}

#[test]
fn errors_and_debug_never_quote_the_message() {
    let secret = "sk-ant-oat01-very-secret";
    let text = format!(r#"{{"type":"hello","device_id":1,"version":"{secret}"}}"#);
    let err = Control::decode(&text).unwrap_err();
    assert!(!err.to_string().contains(secret), "{err}");
    let msg = Control::Req {
        id: RequestId([1; 16]),
        provider: Provider::Claude,
        path: "/v1/messages".into(),
        query: String::new(),
        headers: vec![("authorization".into(), secret.into())],
        body_len: 0,
        rid: None,
    };
    let debug = format!("{msg:?}");
    assert!(!debug.contains(secret));
    assert_eq!(debug, format!("Control::req({})", RequestId([1; 16])));
}

// --- versions --------------------------------------------------------------------------

fn v(s: &str) -> Version {
    Version::parse(s).unwrap_or_else(|| panic!("{s}"))
}

#[test]
fn version_compare() {
    let ordered = [
        "0.9.9",
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-alpha.beta",
        "1.0.0-beta",
        "1.0.0-beta.2",
        "1.0.0-beta.11",
        "1.0.0-rc.1",
        "1.0.0",
        "1.0.1",
        "1.2.0",
        "1.10.0",
        "2.0.0",
    ];
    for pair in ordered.windows(2) {
        assert!(v(pair[0]) < v(pair[1]), "{} < {}", pair[0], pair[1]);
    }
    assert_eq!(v("1.2.3"), Version::new(1, 2, 3));
    assert_eq!(v("1.2.3-rc.1").to_string(), "1.2.3-rc.1");
    for bad in [
        "",
        "1",
        "1.2",
        "1.2.3.4",
        "01.2.3",
        "1.2.3-",
        "1.2.3-01",
        "1.2.3+build",
        "v1.2.3",
        "1.2.x",
        "1.2.3-a..b",
    ] {
        assert!(Version::parse(bad).is_none(), "{bad}");
    }
}

#[test]
fn minimum_version_now_refuses_at_once() {
    let rule = MinVersion {
        min: v("2.1.0"),
        enforce: Enforce::Now,
    };
    assert_eq!(rule.check("2.1.0", NOW), Verdict::Ok);
    assert_eq!(rule.check("2.2.0-beta", NOW), Verdict::Ok);
    assert_eq!(
        rule.check("2.0.9", NOW),
        Verdict::UpgradeRequired { min: v("2.1.0") }
    );
    assert_eq!(
        rule.check("2.1.0-rc.1", NOW),
        Verdict::UpgradeRequired { min: v("2.1.0") }
    );
    assert_eq!(
        rule.check("garbage", NOW),
        Verdict::UpgradeRequired { min: v("2.1.0") }
    );
    assert_eq!(UPGRADE_CLOSE_CODE, 4426);
}

#[test]
fn minimum_version_in_24h_warns_until_the_deadline() {
    let rule = MinVersion::in_24h(v("2.1.0"), NOW);
    assert_eq!(rule.deadline(), Some(NOW + 86400));
    assert_eq!(
        rule.check("2.0.0", NOW + 86399),
        Verdict::Warn {
            min: v("2.1.0"),
            deadline: Some(NOW + 86400)
        }
    );
    assert_eq!(
        rule.check("2.0.0", NOW + 86400),
        Verdict::UpgradeRequired { min: v("2.1.0") }
    );
    assert_eq!(rule.check("2.1.1", NOW + 999_999), Verdict::Ok);
}

#[test]
fn minimum_version_never_only_warns() {
    let rule = MinVersion {
        min: v("2.1.0"),
        enforce: Enforce::Never,
    };
    assert_eq!(
        rule.check("1.0.0", i64::MAX),
        Verdict::Warn {
            min: v("2.1.0"),
            deadline: None
        }
    );
    assert_eq!(rule.deadline(), None);
}

// --- helpers ---------------------------------------------------------------------------

fn base64_encode(b: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(b)
}

fn base64_decode(s: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(s).unwrap()
}
