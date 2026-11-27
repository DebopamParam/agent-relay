//! The v1 tests/test_routing.py (now deprecated/tests/test_routing.py, not run), one Rust test per Python case, same names in snake_case.
//! Python's `time.time()` is a fixed `T` here: every function takes the time.
//! Cases that differ on purpose are marked `PORTING:` and listed in crates/policy/PORTING.md.

use policy::access::{AdminSessions, Attempts};
use policy::consts::*;
use policy::json::{parse, Json, Object};
use policy::request::{digest, prefix_chain};
use policy::*;
use provider::{Meta, Secret};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};

const T: f64 = 1_800_000_000.0;
const CODEX: Provider = Provider::Codex;
const CLAUDE: Provider = Provider::Claude;
const H5: Window = Window::FiveHour;
const WEEK: Window = Window::Week;

fn cfg() -> Config {
    Config::default()
}

/// `donor(name, share=20, donated=0, providers=("codex",), slots=64)`.
fn donor_with(name: &str, share: f64, donated: f64, providers: &[Provider], slots: i64) -> Donor {
    let shares = providers
        .iter()
        .map(|p| (*p, BTreeMap::from([(H5, share), (WEEK, 50.0)])))
        .collect();
    let mut d = Donor::new(name, name, "sha", 0.0, shares);
    for p in providers {
        d.windows.insert(
            *p,
            BTreeMap::from([(
                H5,
                WindowState::plain(10.0, 10.0 + donated, Some(T + 3600.0)),
            )]),
        );
    }
    d.last_seen = T;
    d.slots = slots;
    d
}

fn donor(name: &str) -> Donor {
    donor_with(name, 20.0, 0.0, &[CODEX], 64)
}

fn donated(name: &str, donated: f64) -> Donor {
    donor_with(name, 20.0, donated, &[CODEX], 64)
}

fn agents(name: &str, providers: &[Provider]) -> Donor {
    donor_with(name, 20.0, 0.0, providers, 64)
}

fn slots(name: &str, slots: i64) -> Donor {
    donor_with(name, 20.0, 0.0, &[CODEX], slots)
}

type Routed = (Option<String>, Option<&'static str>);

fn ids(got: (Option<&Donor>, Option<How>)) -> Routed {
    (got.0.map(|d| d.id.clone()), got.1.map(How::as_str))
}

fn want(id: Option<&str>, how: Option<&'static str>) -> Routed {
    (id.map(String::from), how)
}

/// `route(donors, pinned, t, provider="codex", size=0, cached=None, idle=False)`.
fn rt(donors: &[&Donor], pinned: Option<&Donor>, t: f64) -> Routed {
    rtx(donors, pinned, t, CODEX, 0.0, false)
}

fn rtx(
    donors: &[&Donor],
    pinned: Option<&Donor>,
    t: f64,
    provider: Provider,
    size: f64,
    idle: bool,
) -> Routed {
    ids(route(
        &cfg(),
        donors,
        pinned,
        t,
        provider,
        size,
        &HashMap::new(),
        idle,
    ))
}

fn quota(primary: Option<f64>, primary_reset: Option<f64>, secondary: Option<f64>) -> Quota {
    Quota {
        primary_pct: primary,
        primary_reset_at: primary_reset,
        secondary_pct: secondary,
        ..Quota::default()
    }
}

fn consumer(id: &str) -> Consumer {
    Consumer::new(id, id, "", 0.0)
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// `Job(consumer, provider, path, session, headers, body, sub)`: only the body length matters.
fn job(
    c: &Consumer,
    provider: Provider,
    path: &str,
    session: &str,
    body_len: usize,
    sub: bool,
) -> Job {
    let id = format!("req_{}", NEXT.fetch_add(1, Ordering::Relaxed));
    Job::new(id, c, provider, path, session, body_len, sub, T)
}

fn pool(donors: Vec<Donor>) -> Pool {
    let mut p = Pool::new(cfg());
    p.donors = donors;
    p
}

fn donor_of(p: &Pool, job_id: &str) -> Option<String> {
    p.job(job_id).and_then(|j| j.donor.clone())
}

fn hs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// `{**headers, name: value}`.
fn with(headers: &[(String, String)], name: &str, value: &str) -> Vec<(String, String)> {
    let mut out = headers.to_vec();
    match out.iter_mut().find(|(k, _)| k == name) {
        Some(slot) => slot.1 = value.to_string(),
        None => out.push((name.to_string(), value.to_string())),
    }
    out
}

fn obj(text: &str) -> Object {
    match parse(text.as_bytes()).expect("test JSON") {
        Json::Object(o) => o,
        _ => panic!("not an object"),
    }
}

fn meta(pairs: &[(&str, &str)]) -> Meta {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// `json.dumps(body)` with Python's default separators, for the body length a test job has.
fn py_dumps(j: &Json) -> String {
    match j {
        Json::Object(o) => {
            let items: Vec<String> = o
                .iter()
                .map(|(k, v)| format!("{}: {}", Json::Str(k.to_string()).dumps(), py_dumps(v)))
                .collect();
            format!("{{{}}}", items.join(", "))
        }
        Json::Array(a) => format!(
            "[{}]",
            a.iter().map(py_dumps).collect::<Vec<_>>().join(", ")
        ),
        other => other.dumps(),
    }
}

fn approx(a: f64, b: f64) {
    assert!(
        (a - b).abs() < 1e-7 * a.abs().max(b.abs()).max(1.0),
        "{a} != {b}"
    );
}

// --- Routing ---------------------------------------------------------------------------

#[test]
fn new_session_goes_to_most_remaining_budget() {
    let (a, b) = (donated("a", 18.0), donated("b", 2.0));
    assert_eq!(rt(&[&a, &b], None, T), want(Some("b"), Some("new")));
}

#[test]
fn session_stays_pinned_even_when_another_donor_has_more_budget() {
    let (a, b) = (donated("a", 18.0), donor("b"));
    assert_eq!(rt(&[&a, &b], Some(&a), T), want(Some("a"), Some("pinned")));
}

#[test]
fn switches_only_when_pinned_donor_uses_up_its_share() {
    let (a, b) = (donated("a", 20.0), donor("b"));
    assert_eq!(
        rt(&[&a, &b], Some(&a), T),
        want(Some("b"), Some("switched"))
    );
}

#[test]
fn switches_when_provider_limited_the_pinned_donor() {
    let (mut a, b) = (donor("a"), donor("b"));
    a.limited_until = BTreeMap::from([(CODEX, T + 60.0)]);
    assert_eq!(
        rt(&[&a, &b], Some(&a), T),
        want(Some("b"), Some("switched"))
    );
}

#[test]
fn offline_and_paused_donors_are_skipped() {
    let (mut a, mut b, c) = (donor("a"), donor("b"), donor("c"));
    a.last_seen = 0.0;
    b.paused = true;
    assert_eq!(
        rt(&[&a, &b, &c], Some(&a), T),
        want(Some("c"), Some("switched"))
    );
}

#[test]
fn share_counts_from_where_the_window_stood() {
    let mut a = Donor::new(
        "a",
        "a",
        "sha",
        0.0,
        BTreeMap::from([(CODEX, BTreeMap::from([(H5, 20.0), (WEEK, 50.0)]))]),
    );
    a.note_quota(CODEX, &quota(Some(40.0), Some(T + 3600.0), None), T);
    a.note_quota(CODEX, &quota(Some(55.0), Some(T + 3600.0), None), T);
    assert_eq!(a.donated(CODEX, H5, T), 15.0);
    a.note_quota(CODEX, &quota(Some(61.0), Some(T + 3600.0), None), T);
    assert!(a.headroom(CODEX, T, false) <= 0.0);
}

#[test]
fn share_frees_when_the_window_resets() {
    let mut a = donated("a", 20.0);
    let later = T + 7200.0;
    assert_eq!(a.donated(CODEX, H5, later), 0.0);
    a.note_quota(CODEX, &quota(Some(2.0), Some(later + 18000.0), None), later);
    assert_eq!(a.windows[&CODEX][&H5].base, 2.0);
}

#[test]
fn no_capacity() {
    assert_eq!(rt(&[&donated("a", 20.0)], None, T), want(None, None));
}

#[test]
fn routes_only_to_donors_sharing_that_agent() {
    let (a, b) = (agents("a", &[CODEX]), agents("b", &[CLAUDE]));
    assert_eq!(
        rtx(&[&a, &b], None, T, CLAUDE, 0.0, false),
        want(Some("b"), Some("new"))
    );
    assert_eq!(rtx(&[&a], None, T, CLAUDE, 0.0, false), want(None, None));
}

#[test]
fn agents_have_separate_shares() {
    let mut a = agents("a", &[CODEX, CLAUDE]);
    a.windows.get_mut(&CODEX).unwrap().get_mut(&H5).unwrap().pct = 40.0; // Codex share used up, Claude untouched.
    assert_eq!(rtx(&[&a], None, T, CODEX, 0.0, false), want(None, None));
    assert_eq!(
        rtx(&[&a], None, T, CLAUDE, 0.0, false),
        want(Some("a"), Some("new"))
    );
    assert_eq!(a.state(&cfg(), T), DonorState::Ready);
}

#[test]
fn skips_an_agent_the_donor_device_is_not_signed_in_to() {
    let mut a = agents("a", &[CODEX, CLAUDE]);
    a.logins = Some(vec![CODEX]);
    assert_eq!(rtx(&[&a], None, T, CLAUDE, 0.0, false), want(None, None));
    assert_eq!(
        a.public(&cfg(), T)["providers"]["claude"]["state"],
        "no_login"
    );
}

// --- SubAgents -------------------------------------------------------------------------
// Sub-agents send their parent's session id. Each is routed as a session of its own.

fn sub_codex() -> Vec<(String, String)> {
    hs(&[("session-id", "s1"), ("thread-id", "s1")])
}

fn sub_claude() -> Vec<(String, String)> {
    hs(&[("x-claude-code-session-id", "s1")])
}

fn empty() -> Object {
    Object::new()
}

#[test]
fn the_main_thread_keeps_its_session_key() {
    let s1 = (Some("s1".to_string()), None);
    assert_eq!(session_ids(CODEX, &sub_codex(), Some(&empty())), s1);
    assert_eq!(session_ids(CLAUDE, &sub_claude(), Some(&empty())), s1);
    assert_eq!(
        session_key("csm_a", CODEX, &sub_codex(), Some(&empty())),
        session_key("csm_a", CODEX, &hs(&[("session_id", "s1")]), Some(&empty()))
    );
}

#[test]
fn each_sub_agent_gets_its_own_stable_key() {
    for (provider, main, name) in [
        (CODEX, sub_codex(), "thread-id"),
        (CLAUDE, sub_claude(), "x-claude-code-agent-id"),
    ] {
        let keys: Vec<String> = ["t1", "t2", "t1"]
            .iter()
            .map(|sub| session_key("csm_a", provider, &with(&main, name, sub), Some(&empty())))
            .collect();
        assert_eq!(keys[0], keys[2], "{provider}");
        let distinct: std::collections::HashSet<String> = [
            session_key("csm_a", provider, &main, Some(&empty())),
            keys[0].clone(),
            keys[1].clone(),
        ]
        .into();
        assert_eq!(distinct.len(), 3, "{provider}");
    }
}

#[test]
fn a_malformed_sub_agent_id_falls_back_to_the_parent_session() {
    let long = "x".repeat(129);
    for bad in ["", long.as_str(), "caf\u{e9}", "a\nb"] {
        let headers = with(&sub_claude(), "x-claude-code-agent-id", bad);
        assert_eq!(
            session_ids(CLAUDE, &headers, Some(&empty())),
            (Some("s1".to_string()), None),
            "{bad:?}"
        );
    }
}

#[test]
fn the_two_agents_never_share_a_session_key() {
    let same = hs(&[
        ("session-id", "s1"),
        ("x-claude-code-session-id", "s1"),
        ("thread-id", "t1"),
        ("x-claude-code-agent-id", "t1"),
    ]);
    assert_ne!(
        session_key("csm_a", CODEX, &same, Some(&empty())),
        session_key("csm_a", CLAUDE, &same, Some(&empty()))
    );
    assert_ne!(
        session_key("csm_a", CODEX, &same, Some(&empty())),
        session_key("csm_b", CODEX, &same, Some(&empty()))
    );
}

#[test]
fn sub_agents_of_one_thread_spread_evenly_and_stay_put() {
    let c = consumer("csm_a");
    let mut relay = pool(vec![donor("a"), donor("b"), donor("c")]);
    let mut placed = Vec::new();
    for n in 0..9 {
        let id = relay.add_job(job(
            &c,
            CODEX,
            "/responses",
            &format!("sub-{n}"),
            40000,
            true,
        ));
        assert_eq!(relay.assign(&id, T), Some(How::New));
        placed.push(donor_of(&relay, &id).unwrap());
    }
    let mut counts: Vec<usize> = ["a", "b", "c"]
        .iter()
        .map(|d| placed.iter().filter(|p| p == d).count())
        .collect();
    counts.sort();
    assert_eq!(counts, vec![3, 3, 3]);
    for (n, home) in placed.iter().enumerate() {
        let id = relay.add_job(job(&c, CODEX, "/responses", &format!("sub-{n}"), 0, false));
        assert_eq!(relay.assign(&id, T), Some(How::Pinned));
        assert_eq!(donor_of(&relay, &id).as_ref(), Some(home));
    }
    assert!(relay.sessions.values().all(|s| s.sub));
}

#[test]
fn a_request_only_ever_lands_on_a_donor_sharing_its_agent() {
    let c = consumer("csm_a");
    let (codex_only, claude_only) = (agents("x", &[CODEX]), agents("y", &[CLAUDE]));
    let both = agents("z", &[CODEX, CLAUDE]);
    let mut relay = pool(vec![codex_only, claude_only, both]);
    for n in 0..40 {
        for (provider, never) in [(CODEX, "y"), (CLAUDE, "x")] {
            let id = relay.add_job(job(
                &c,
                provider,
                "/",
                &format!("{provider}-{n}"),
                0,
                n % 2 == 1,
            ));
            assert!(relay.assign(&id, T).is_some());
            let d = donor_of(&relay, &id).unwrap();
            assert!(relay.donor(&d).unwrap().shares.contains_key(&provider));
            assert_ne!(d, never);
        }
    }
    // Heavy load on the only donors of one agent never spills that agent onto the other's donor.
    let codex_only = relay.donor("x").unwrap().clone();
    let mut claude_only = relay.donor("y").unwrap().clone();
    assert_eq!(
        rtx(&[&codex_only], None, T, CLAUDE, 0.0, false),
        want(None, None)
    );
    claude_only.note_load(CLAUDE, 1e9, T);
    assert_eq!(
        rtx(&[&codex_only, &claude_only], None, T, CLAUDE, 0.0, false),
        want(Some("y"), Some("new"))
    );
}

#[test]
fn a_session_cannot_be_reused_by_the_other_agent() {
    let c = consumer("csm_a");
    let mut relay = pool(vec![agents("z", &[CODEX, CLAUDE])]);
    assert_eq!(
        relay.submit(job(&c, CODEX, "/responses", "same-key", 0, false), T),
        Some(How::New)
    );
    assert_eq!(
        relay.submit(job(&c, CLAUDE, "/v1/messages", "same-key", 0, false), T),
        None
    );
}

#[test]
fn sub_agents_may_use_any_model_of_their_own_provider_only() {
    let m = |s: &str| Json::Str(s.to_string());
    for model in ["gpt-6.1-sol", "gpt-6-astra", "codex-mini-latest"] {
        assert!(model_allowed(CODEX, Some(&m(model))));
    }
    for model in ["claude-haiku-5-5", "claude-sonnet-5-5"] {
        assert!(model_allowed(CLAUDE, Some(&m(model))));
        assert!(!model_allowed(CODEX, Some(&m(model))));
    }
    assert!(!model_allowed(CLAUDE, Some(&m("gpt-6-astra"))));
}

// --- FairLoad --------------------------------------------------------------------------
// Where a session goes when it needs a donor: fair by load and share, and cache aware.

/// `FairLoad.job(session, body=None, size=40000)`.
fn fl_job(c: &Consumer, session: &str, body: Option<&Object>) -> Job {
    let len = match body {
        Some(b) => py_dumps(&Json::Object(b.clone())).len(),
        None => 40000,
    };
    let mut j = job(c, CODEX, "/responses", session, len, false);
    j.chain = prefix_chain(CODEX, body);
    j
}

/// `run_turn(relay, job, tokens=(10000, 0, 500))`.
fn run_turn(relay: &mut Pool, j: Job, tokens: (i64, i64, i64)) -> Option<How> {
    let id = relay.add_job(j);
    let how = relay.assign(&id, T);
    relay.finish(&id, tokens, T);
    relay.release(&id);
    how
}

const TURN: (i64, i64, i64) = (10000, 0, 500);

fn msg(role: &str, content: &str) -> String {
    format!(r#"{{"role": "{role}", "content": "{content}"}}"#)
}

fn codex_body(model: &str, input: &[String]) -> Object {
    obj(&format!(
        r#"{{"model": "{model}", "instructions": "be brief", "input": [{}]}}"#,
        input.join(", ")
    ))
}

#[test]
fn load_is_tokens_not_sessions() {
    let (mut a, mut b) = (donor("a"), donor("b"));
    a.note_load(CODEX, 50000.0, T); // one heavy main thread
    for _ in 0..3 {
        b.note_load(CODEX, 2000.0, T); // three small sub-agents
    }
    assert_eq!(
        rtx(&[&a, &b], None, T, CODEX, 5000.0, false),
        want(Some("b"), Some("new"))
    );
}

#[test]
fn running_requests_count_before_they_finish() {
    let c = consumer("csm_a");
    let mut relay = pool(vec![donor("a"), donor("b")]);
    let first = relay.add_job(fl_job(&c, "one", None));
    let second = relay.add_job(fl_job(&c, "two", None));
    relay.assign(&first, T);
    relay.assign(&second, T);
    assert_ne!(donor_of(&relay, &first), donor_of(&relay, &second));
    relay.release(&first);
    relay.release(&second);
    let pending: Vec<f64> = relay.donors.iter().map(|d| d.pending[&CODEX]).collect();
    assert_eq!(pending, vec![0.0, 0.0]);
}

#[test]
fn a_rerouted_request_frees_the_load_it_held() {
    let c = consumer("csm_a");
    let mut relay = pool(vec![donor("a"), donor("b")]);
    let id = relay.add_job(fl_job(&c, "one", None));
    relay.assign(&id, T);
    let first = donor_of(&relay, &id).unwrap();
    assert!(relay.withdraw(&id));
    assert_eq!(relay.donor(&first).unwrap().pending[&CODEX], 0.0);
}

#[test]
fn donors_are_used_in_proportion_to_the_share_they_have_left() {
    let c = consumer("csm_a");
    let mut relay = pool(vec![
        donor_with("a", 40.0, 0.0, &[CODEX], 64),
        donor_with("b", 20.0, 0.0, &[CODEX], 64),
        donor_with("c", 20.0, 0.0, &[CODEX], 64),
    ]);
    for n in 0..80 {
        run_turn(&mut relay, fl_job(&c, &format!("s{n}"), None), TURN);
    }
    let per: Vec<usize> = ["a", "b", "c"]
        .iter()
        .map(|d| relay.sessions.values().filter(|s| s.donor_id == *d).count())
        .collect();
    assert_eq!(per, vec![40, 20, 20]);
}

#[test]
fn recent_load_fades() {
    let mut a = donor("a");
    a.note_load(CODEX, 8000.0, T);
    approx(a.load(CODEX, T + 600.0), 4000.0);
    assert!(a.load(CODEX, T + 7200.0) < 5.0);
}

#[test]
fn a_warm_session_never_moves_for_balance() {
    let (mut a, b) = (donor("a"), donor("b"));
    a.note_load(CODEX, 1e7, T);
    assert_eq!(
        rtx(&[&a, &b], Some(&a), T, CODEX, 50000.0, false),
        want(Some("a"), Some("pinned"))
    );
}

#[test]
fn an_idle_session_moves_to_a_much_less_loaded_donor_only() {
    let (mut a, mut b) = (donor("a"), donor("b"));
    a.note_load(CODEX, 60000.0, T);
    b.note_load(CODEX, 55000.0, T);
    assert_eq!(
        rtx(&[&a, &b], Some(&a), T, CODEX, 5000.0, true),
        want(Some("a"), Some("pinned"))
    ); // within the margin
    b.recent.clear();
    assert_eq!(
        rtx(&[&a, &b], Some(&a), T, CODEX, 5000.0, true),
        want(Some("b"), Some("rebalanced"))
    );
}

#[test]
fn the_relay_treats_a_session_as_idle_once_its_cache_has_expired() {
    let c = consumer("csm_a");
    let mut relay = pool(vec![donor("a"), donor("b")]);
    run_turn(&mut relay, fl_job(&c, "main", None), (60000, 0, 500));
    let home = relay.sessions["main"].donor_id.clone();
    assert_eq!(
        run_turn(&mut relay, fl_job(&c, "main", None), (60000, 50000, 500)),
        Some(How::Pinned)
    );
    relay.sessions.get_mut("main").unwrap().last_at -= relay.cfg.cache_ttl_seconds + 1.0;
    assert_eq!(
        run_turn(&mut relay, fl_job(&c, "main", None), TURN),
        Some(How::Rebalanced)
    );
    assert_ne!(relay.sessions["main"].donor_id, home);
}

#[test]
fn prompts_share_a_cached_start_as_far_as_they_agree() {
    let cfg = cfg();
    let x = "x".repeat(4000);
    let y = "y".repeat(4000);
    let z = "z".repeat(4000);
    let base = codex_body("gpt-6.1-sol", &[msg("user", &x)]);
    let longer = codex_body("gpt-6.1-sol", &[msg("user", &x), msg("assistant", &y)]);
    let other = codex_body("gpt-6.1-sol", &[msg("user", &z)]);
    let renamed = codex_body("gpt-6-astra", &[msg("user", &x), msg("assistant", &y)]);
    let mut a = donor("a");
    a.note_prefix(&cfg, CODEX, &prefix_chain(CODEX, Some(&base)), T);
    let whole = prefix_chain(CODEX, Some(&base)).last().unwrap().1;
    approx(
        a.cached_prefix(&cfg, CODEX, &prefix_chain(CODEX, Some(&longer)), T),
        whole,
    );
    assert!(a.cached_prefix(&cfg, CODEX, &prefix_chain(CODEX, Some(&other)), T) < 10.0);
    assert_eq!(
        a.cached_prefix(&cfg, CODEX, &prefix_chain(CODEX, Some(&renamed)), T),
        0.0
    );
    let later = T + cfg.cache_ttl_seconds + 1.0;
    assert_eq!(
        a.cached_prefix(&cfg, CODEX, &prefix_chain(CODEX, Some(&longer)), later),
        0.0
    );
}

#[test]
fn cache_markers_moving_between_turns_do_not_hide_the_shared_start() {
    fn turn(texts: &[String]) -> Object {
        let n = texts.len();
        let messages: Vec<String> = texts
            .iter()
            .enumerate()
            .map(|(i, x)| {
                let mark = if i + 1 == n {
                    r#", "cache_control": {"type": "ephemeral"}"#
                } else {
                    ""
                };
                format!(
                    r#"{{"role": "user", "content": [{{"type": "text", "text": "{x}"{mark}}}]}}"#
                )
            })
            .collect();
        obj(&format!(
            r#"{{"model": "claude-opus-5-5", "system": "s", "messages": [{}]}}"#,
            messages.join(", ")
        ))
    }
    let cfg = cfg();
    let mut a = agents("a", &[CLAUDE]);
    let one = "one".repeat(500);
    let first = prefix_chain(CLAUDE, Some(&turn(std::slice::from_ref(&one))));
    a.note_prefix(&cfg, CLAUDE, &first, T);
    let next = prefix_chain(CLAUDE, Some(&turn(&[one, "two".into()])));
    approx(
        a.cached_prefix(&cfg, CLAUDE, &next, T),
        first.last().unwrap().1,
    );
}

fn history(n: usize, tag: bool) -> Vec<String> {
    let h = "h".repeat(8000);
    (0..n)
        .map(|i| {
            if tag {
                msg("user", &format!("turn {i} {h}"))
            } else {
                msg("user", &h)
            }
        })
        .collect()
}

#[test]
fn a_forked_sub_agent_leans_toward_the_donor_holding_its_history() {
    let c = consumer("csm_a");
    let mut relay = pool(vec![donor("a"), donor("b"), donor("c")]);
    let hist = history(40, true); // about 80k tokens
    let parent = codex_body("gpt-6.1-sol", &hist);
    run_turn(
        &mut relay,
        fl_job(&c, "main", Some(&parent)),
        (80000, 72000, 500),
    ); // well into the conversation
    let home = relay.sessions["main"].donor_id.clone();
    let mut forked_input = hist.clone();
    forked_input.push(msg("user", "SUBTASK 1"));
    let forked = codex_body("gpt-6.1-sol", &forked_input);
    let fresh = codex_body(
        "gpt-6.1-sol",
        &[msg("user", &format!("SUBTASK 2 {}", "f".repeat(8000)))],
    );
    let a = relay.add_job(fl_job(&c, "fork", Some(&forked)));
    let b = relay.add_job(fl_job(&c, "fresh", Some(&fresh)));
    relay.assign(&a, T);
    relay.assign(&b, T);
    assert_eq!(donor_of(&relay, &a).unwrap(), home); // the cached history is worth more than an idle donor
    assert_ne!(donor_of(&relay, &b).unwrap(), home); // nothing cached for it, so it takes an idle donor
    let ja = relay.job(&a).unwrap();
    assert!(ja.reserved.as_ref().unwrap().1 < ja.size / 5.0);
}

#[test]
fn cache_affinity_can_be_turned_off_to_spread_regardless() {
    let c = consumer("csm_a");
    let mut relay = pool(vec![donor("a"), donor("b")]);
    let hist = history(40, true);
    let parent = codex_body("gpt-6.1-sol", &hist);
    run_turn(
        &mut relay,
        fl_job(&c, "main", Some(&parent)),
        (80000, 72000, 500),
    );
    let home = relay.sessions["main"].donor_id.clone();
    let mut input = hist.clone();
    input.push(msg("user", "SUBTASK 1"));
    let id = relay.add_job(fl_job(&c, "fork", Some(&codex_body("gpt-6.1-sol", &input))));
    relay.cfg.cache_affinity = 0.0; // mock.patch.object(server, "CACHE_AFFINITY", 0.0)
    relay.assign(&id, T);
    relay.cfg.cache_affinity = 1.0;
    assert_ne!(donor_of(&relay, &id).unwrap(), home);
}

#[test]
fn forked_sub_agents_still_spread_once_the_cache_is_worth_less_than_the_imbalance() {
    let c = consumer("csm_a");
    let mut relay = pool(vec![donor("a"), donor("b")]);
    let hist = history(4, false); // about 8k tokens
    let parent = codex_body("gpt-6.1-sol", &hist);
    run_turn(
        &mut relay,
        fl_job(&c, "main", Some(&parent)),
        (8000, 0, 500),
    );
    let home = relay.sessions["main"].donor_id.clone();
    let mut homes = Vec::new();
    for n in 0..30 {
        let mut input = hist.clone();
        input.push(msg("user", &format!("SUBTASK {n}")));
        let id = relay.add_job(fl_job(
            &c,
            &format!("fork-{n}"),
            Some(&codex_body("gpt-6.1-sol", &input)),
        ));
        relay.assign(&id, T);
        homes.push(donor_of(&relay, &id).unwrap());
    }
    // A cached fork costs its donor about an eighth of a cold one, so the donor holding the
    // history takes more of them, and the load the two donors carry stays level.
    let at_home = homes.iter().filter(|h| **h == home).count();
    assert!(at_home as f64 > homes.len() as f64 / 2.0);
    assert!(homes.len() - at_home >= 3);
    let loads: Vec<f64> = relay.donors.iter().map(|d| d.load(CODEX, T)).collect();
    assert!((loads[0] - loads[1]).abs() < 9000.0);
}

// --- Slots -----------------------------------------------------------------------------
// Donors report their slots and stay alive while full; requests wait for a slot.

fn slot_job(c: &Consumer, session: &str) -> Job {
    job(c, CODEX, "/responses", session, 8000, false)
}

#[test]
fn a_full_donor_that_sends_heartbeats_is_not_offline() {
    let mut d = slots("a", 2);
    d.beats = true;
    d.active_jobs = 2;
    d.last_seen = T - 10.0; // has not polled for a while: every slot is busy
    assert_eq!(d.state(&cfg(), T), DonorState::Busy);
    d.last_seen = T - HEARTBEAT_STALE_SECONDS - 1.0;
    assert_eq!(d.state(&cfg(), T), DonorState::Offline); // heartbeats stopped: gone within seconds
}

#[test]
fn an_older_donor_without_heartbeats_keeps_the_longer_grace() {
    let mut d = Donor::new(
        "a",
        "a",
        "sha",
        0.0,
        BTreeMap::from([(CODEX, BTreeMap::from([(H5, 20.0), (WEEK, 20.0)]))]),
    );
    assert_eq!(d.slots, DEFAULT_SLOTS);
    d.last_seen = T - 30.0;
    assert_eq!(d.state(&cfg(), T), DonorState::Ready);
    d.last_seen = T - DONOR_STALE_SECONDS - 1.0;
    assert_eq!(d.state(&cfg(), T), DonorState::Offline);
}

#[test]
fn a_new_session_goes_to_a_donor_with_a_free_slot() {
    let (mut a, mut b) = (slots("a", 1), slots("b", 1));
    a.active_jobs = 1;
    b.note_load(CODEX, 1e6, T); // far more loaded, but it has a slot
    assert_eq!(rt(&[&a, &b], None, T), want(Some("b"), Some("new")));
}

#[test]
fn a_warm_session_waits_for_its_own_full_donor() {
    let (mut a, b) = (slots("a", 1), slots("b", 1));
    a.active_jobs = 1;
    assert_eq!(rt(&[&a, &b], Some(&a), T), want(Some("a"), Some("pinned")));
}

#[test]
fn when_every_donor_is_full_requests_wait_and_are_served_oldest_first() {
    let c = consumer("csm_a");
    let mut relay = pool(vec![slots("a", 1), slots("b", 1)]);
    let jobs: Vec<String> = (0..4)
        .map(|n| relay.add_job(slot_job(&c, &format!("s{n}"))))
        .collect();
    let hows: Vec<Option<How>> = jobs.iter().map(|j| relay.assign(j, T)).collect();
    assert_eq!(
        hows,
        vec![
            Some(How::New),
            Some(How::New),
            Some(How::Queued),
            Some(How::Queued)
        ]
    );
    let d0 = donor_of(&relay, &jobs[0]).unwrap();
    assert_eq!(relay.poll(&d0, T).as_ref(), Some(&jobs[0]));
    let first = donor_of(&relay, &jobs[1]).unwrap();
    assert_eq!(relay.poll(&first, T).as_ref(), Some(&jobs[1]));
    relay.release(&jobs[1]);
    assert_eq!(relay.poll(&first, T).as_ref(), Some(&jobs[2])); // the oldest waiting request, wherever a slot frees
    assert_eq!(relay.sessions["s2"].donor_id, first);
    assert_eq!(
        relay.waiting.iter().cloned().collect::<Vec<_>>(),
        vec![jobs[3].clone()]
    );
}

#[test]
fn a_request_held_by_a_donor_that_went_silent_moves_at_once() {
    let c = consumer("csm_a");
    let (mut a, b) = (slots("a", 1), slots("b", 1));
    a.beats = true;
    let mut relay = pool(vec![a]);
    let id = relay.add_job(slot_job(&c, "s"));
    relay.assign(&id, T);
    assert_eq!(relay.poll("a", T).as_ref(), Some(&id));
    relay.donors.push(b);
    assert!(!relay.tend(&id, T));
    relay.donor_mut("a").unwrap().last_seen = T - HEARTBEAT_STALE_SECONDS - 1.0;
    assert!(relay.tend(&id, T));
    let a = relay.donor("a").unwrap();
    assert_eq!((a.active_jobs, a.inflight[&CODEX]), (0, 0.0));
    assert_eq!(relay.assign(&id, T), Some(How::Switched));
    assert_eq!(donor_of(&relay, &id).as_deref(), Some("b"));
}

#[test]
fn a_warm_session_moves_after_the_pin_wait_only_to_a_free_slot() {
    let c = consumer("csm_a");
    let (a, b) = (slots("a", 1), slots("b", 1));
    let mut relay = pool(vec![a]);
    let first = relay.add_job(slot_job(&c, "s"));
    relay.assign(&first, T);
    relay.poll("a", T);
    relay.donors.push(b);
    relay.donor_mut("b").unwrap().active_jobs = 1;
    let second = relay.add_job(slot_job(&c, "s"));
    assert_eq!(relay.assign(&second, T), Some(How::Pinned));
    relay.job_mut(&second).unwrap().placed_at -= relay.cfg.pin_wait_seconds + 1.0;
    assert!(!relay.tend(&second, T)); // nowhere better to go
    relay.donor_mut("b").unwrap().active_jobs = 0;
    assert!(relay.tend(&second, T));
    assert_eq!(relay.assign(&second, T), Some(How::Switched));
    assert_eq!(donor_of(&relay, &second).as_deref(), Some("b"));
}

// --- Faults ----------------------------------------------------------------------------
// Donor-side faults before the first byte move the request and take the donor out.

#[test]
fn what_counts_as_a_donor_fault() {
    let provider = [("content-type", "application/json")];
    let cases: Vec<(u16, Meta, Option<&str>)> = vec![
        (
            429,
            meta(&[("relay-reason", "upstream_limit")]),
            Some("limit"),
        ),
        (429, meta(&provider), None),
        (401, meta(&provider), Some("login_rejected")),
        (403, meta(&provider), Some("forbidden")),
        (
            503,
            meta(&[("relay-reason", "login_unavailable")]),
            Some("login_unavailable"),
        ),
        (503, meta(&[]), Some("login_unavailable")), // an older donor's own refusal
        (503, meta(&provider), None),                // the provider's own outage goes back as it is
        (
            502,
            meta(&[("relay-reason", "unreachable")]),
            Some("unreachable"),
        ),
        (502, meta(&[]), Some("unreachable")),
        (400, meta(&[]), None),
        (200, meta(&provider), None),
    ];
    for (status, m, expected) in cases {
        assert_eq!(
            donor_fault(status, &m).map(DonorFault::as_str),
            expected,
            "{status} {m:?}"
        );
    }
}

#[test]
fn a_rejected_login_is_skipped_until_the_donor_offers_it_again() {
    let cfg = cfg();
    let (mut a, b) = (donor("a"), donor("b"));
    a.logins = Some(vec![CODEX]);
    a.note_fault(CODEX, FaultState::LoginRejected, T);
    assert_eq!(
        a.public(&cfg, T)["providers"]["codex"]["state"],
        "login_rejected"
    );
    assert_eq!(
        rt(&[&a, &b], Some(&a), T),
        want(Some("b"), Some("switched"))
    );
    a.note_logins(vec![CODEX], T); // a report from before the donor noticed: still rejected
    assert!(!a.eligible(&cfg, CODEX, T));
    a.note_logins(vec![], T); // the donor stopped offering it
    assert_eq!(
        a.provider_state(&cfg, CODEX, T, false),
        ProviderState::LoginRejected
    );
    a.note_logins(vec![CODEX], T); // and offers it again: the login on the device changed
    assert!(a.eligible(&cfg, CODEX, T));
}

#[test]
fn an_older_donor_is_tried_again_after_a_while() {
    let cfg = cfg();
    let mut a = donor("a");
    a.note_fault(CODEX, FaultState::LoginRejected, T);
    assert!(!a.eligible(&cfg, CODEX, T + LOGIN_RETRY_SECONDS - 1.0));
    assert_eq!(
        a.provider_state(&cfg, CODEX, T + LOGIN_RETRY_SECONDS + 1.0, false),
        ProviderState::Ok
    );
}

#[test]
fn a_donor_that_cannot_reach_its_provider_rests_briefly() {
    let cfg = cfg();
    let mut a = agents("a", &[CODEX, CLAUDE]);
    a.note_fault(CODEX, FaultState::Unreachable, T);
    assert_eq!(
        a.provider_state(&cfg, CODEX, T, false),
        ProviderState::Unreachable
    );
    assert!(a.eligible(&cfg, CLAUDE, T)); // the other agent is unaffected
    assert_eq!(
        a.provider_state(&cfg, CODEX, T + UNREACHABLE_SECONDS + 1.0, false),
        ProviderState::Ok
    );
}

// --- Owner -----------------------------------------------------------------------------
// The device owner pauses agents and sets shares. The admin's share stays the hard cap.

#[test]
fn unset_shares_default_to_seventy_capped_by_the_admin() {
    let mut a = donor("a");
    assert_eq!(a.share(CODEX, H5), 20.0);
    a.shares.get_mut(&CODEX).unwrap().insert(H5, 70.0);
    assert_eq!(a.share(CODEX, H5), 70.0);
    a.shares.get_mut(&CODEX).unwrap().insert(H5, 90.0);
    assert_eq!(a.share(CODEX, H5), 70.0);
    assert_eq!(a.share(CLAUDE, H5), 0.0);
    a.owner = parse_owner(r#"{"shares": {"codex": {"5h": 90}}}"#).unwrap();
    assert_eq!(a.share(CODEX, H5), 90.0);
}

#[test]
fn the_lower_limit_wins() {
    let mut a = donor("a");
    a.owner = parse_owner(r#"{"shares": {"codex": {"5h": 5}}}"#).unwrap();
    assert_eq!(a.share(CODEX, H5), 5.0);
    assert_eq!(a.share(CODEX, WEEK), 50.0); // the owner left the week alone
    a.owner = parse_owner(r#"{"shares": {"codex": {"5h": 90, "week": 100}}}"#).unwrap();
    assert_eq!((a.share(CODEX, H5), a.share(CODEX, WEEK)), (20.0, 50.0));
}

#[test]
fn a_limit_already_used_keeps_the_donor_out() {
    let (mut a, b) = (donated("a", 6.0), donated("b", 6.0));
    a.owner = parse_owner(r#"{"shares": {"codex": {"5h": 5}}}"#).unwrap();
    assert_eq!(
        a.provider_state(&cfg(), CODEX, T, false),
        ProviderState::Exhausted
    );
    assert_eq!(
        rt(&[&a, &b], Some(&a), T),
        want(Some("b"), Some("switched"))
    );
}

#[test]
fn a_paused_agent_is_skipped_and_the_other_still_serves() {
    let cfg = cfg();
    let mut a = agents("a", &[CODEX, CLAUDE]);
    a.owner = parse_owner(r#"{"paused": ["codex"]}"#).unwrap();
    assert!(!a.eligible(&cfg, CODEX, T));
    assert!(a.eligible(&cfg, CLAUDE, T));
    assert_eq!(a.public(&cfg, T)["paused_by"], serde_json::Value::Null);
    a.owner = parse_owner(r#"{"paused": ["codex", "claude"]}"#).unwrap();
    assert_eq!(
        (a.state(&cfg, T), a.public(&cfg, T)["paused_by"].clone()),
        (DonorState::Paused, "owner".into())
    );
    a.paused = true;
    assert_eq!(a.public(&cfg, T)["paused_by"], "admin");
}

#[test]
fn only_known_agents_windows_and_percents_are_kept() {
    let got = parse_owner(
        r#"{"paused": ["codex", "gemini", 3], "shares": {
            "codex": {"5h": 10, "week": 101, "day": 5}, "claude": {"5h": true}, "x": {"5h": 1}}}"#,
    );
    let expected = Owner {
        paused: vec![CODEX],
        shares: BTreeMap::from([(CODEX, BTreeMap::from([(H5, 10.0)]))]),
    };
    assert_eq!(got, Some(expected));
    let long = format!("{{{}}}", " ".repeat(3000));
    for raw in [
        "[]",
        "nope",
        r#"{"paused": "codex"}"#,
        r#"{"shares": []}"#,
        long.as_str(),
    ] {
        assert_eq!(parse_owner(raw), None, "{raw}");
    }
}

#[test]
fn a_pause_that_raced_a_request_moves_it_without_blaming_the_login() {
    assert_eq!(
        donor_fault(503, &meta(&[("relay-reason", "donor_paused")])),
        Some(DonorFault::Paused)
    );
}

// --- Limits ----------------------------------------------------------------------------
// A provider limit benches a donor until the limit it hit lifts, not until the latest reset.

fn bench_on(relay: &mut Pool, m: &Meta, t: f64) -> f64 {
    relay.bench("a", CLAUDE, m, t).unwrap()
}

fn claude_meta(five: &str, week: &str, t: f64) -> Meta {
    let r5 = format!("{}", (t + 3600.0) as i64);
    let r7 = format!("{}", (t + 5.0 * 86400.0) as i64);
    meta(&[
        ("anthropic-ratelimit-unified-5h-utilization", five),
        ("anthropic-ratelimit-unified-7d-utilization", week),
        ("anthropic-ratelimit-unified-5h-reset", &r5),
        ("anthropic-ratelimit-unified-7d-reset", &r7),
    ])
}

#[test]
fn a_full_five_hour_window_lifts_at_its_own_reset() {
    let mut relay = pool(vec![agents("a", &[CLAUDE])]);
    assert_eq!(
        bench_on(&mut relay, &claude_meta("1.0", "0.4", T), T),
        (T + 3600.0).trunc()
    );
}

#[test]
fn a_full_week_waits_for_the_weekly_reset() {
    let mut relay = pool(vec![agents("a", &[CLAUDE])]);
    assert_eq!(
        bench_on(&mut relay, &claude_meta("1.0", "1.0", T), T),
        (T + 5.0 * 86400.0).trunc()
    );
}

#[test]
fn retry_after_decides_when_no_window_is_full() {
    let mut relay = pool(vec![agents("a", &[CLAUDE])]);
    let mut m = claude_meta("0.5", "0.4", T);
    m.insert("retry-after".into(), "120".into());
    assert_eq!(bench_on(&mut relay, &m, T), T + 120.0);
}

#[test]
fn without_a_hint_the_wait_starts_short_and_doubles() {
    let mut relay = pool(vec![agents("a", &[CLAUDE])]);
    let first = bench_on(&mut relay, &Meta::new(), T);
    let second = bench_on(&mut relay, &Meta::new(), T);
    assert_eq!(
        (first - T, second - T),
        (LIMIT_BACKOFF_SECONDS, 2.0 * LIMIT_BACKOFF_SECONDS)
    );
    let mut last = 0.0;
    for _ in 0..20 {
        last = bench_on(&mut relay, &Meta::new(), T);
    }
    assert_eq!(last - T, EXHAUSTED_FALLBACK_SECONDS);
}

#[test]
fn the_donors_own_stop_at_waits_for_the_week() {
    let mut d = agents("a", &[CLAUDE]);
    d.windows.get_mut(&CLAUDE).unwrap().insert(
        WEEK,
        WindowState::plain(10.0, 80.0, Some(T + 2.0 * 86400.0)),
    );
    let mut relay = pool(vec![d]);
    assert_eq!(
        bench_on(&mut relay, &meta(&[("relay-reason", "donor_limit")]), T),
        T + 2.0 * 86400.0
    );
}

// --- OwnDonor --------------------------------------------------------------------------
// A consumer linked to the donor on their own machine is never sent there.

fn me() -> Consumer {
    let mut c = consumer("csm_me");
    c.donor_id = Some("mine".into());
    c
}

#[test]
fn requests_skip_the_consumers_own_donor() {
    let me = me();
    let mut relay = pool(vec![donated("mine", 0.0), donated("other", 15.0)]);
    for n in 0..5 {
        let id = relay.add_job(job(
            &me,
            CODEX,
            "/responses",
            &format!("s-{n}"),
            4000,
            false,
        ));
        relay.assign(&id, T);
        assert_eq!(donor_of(&relay, &id).as_deref(), Some("other"));
    }
}

#[test]
fn with_only_their_own_donor_nothing_is_routed() {
    let me = me();
    let mut relay = pool(vec![donor("mine")]);
    let id = relay.add_job(job(&me, CODEX, "/responses", "s", 1, false));
    assert_eq!(relay.assign(&id, T), None);
    assert_eq!(donor_of(&relay, &id), None);
}

#[test]
fn a_queued_request_is_not_taken_by_their_own_donor() {
    let me = me();
    let mut relay = pool(vec![donor("mine")]);
    let id = relay.add_job(job(&me, CODEX, "/responses", "s", 1, false));
    relay.waiting.push_back(id);
    assert_eq!(relay.next_for("mine", T), None);
}

#[test]
fn requests_skip_the_persons_other_donors() {
    // v2: a person with two computers, one sharing, is never routed to either.
    let me = consumer("csm_me");
    let mut relay = pool(vec![donated("laptop", 0.0), donated("other", 15.0)]);
    for n in 0..5 {
        let mut j = job(&me, CODEX, "/responses", &format!("s-{n}"), 4000, false);
        j.own_donors = vec!["laptop".into()];
        let id = relay.add_job(j);
        relay.assign(&id, T);
        assert_eq!(donor_of(&relay, &id).as_deref(), Some("other"));
    }
    let mut j = job(&me, CODEX, "/responses", "q", 1, false);
    j.own_donors = vec!["laptop".into(), "other".into()];
    let id = relay.add_job(j);
    assert_eq!(relay.assign(&id, T), None);
    relay.waiting.push_back(id);
    assert_eq!(relay.next_for("laptop", T), None);
}

// --- Access ----------------------------------------------------------------------------
// Admin logins, failed attempts and setup keys.

#[test]
fn a_logout_ends_the_session() {
    let mut sessions = AdminSessions::new();
    let sid = protocol::token_urlsafe(32);
    sessions.start(&sid, T);
    assert!(sessions.valid(&sid, T));
    assert!(!sessions.valid(&format!("{sid}x"), T));
    sessions.end(&sid);
    assert!(!sessions.valid(&sid, T));
    assert!(!sessions.valid("", T));
}

#[test]
fn a_session_expires() {
    let mut sessions = AdminSessions::new();
    let sid = protocol::token_urlsafe(32);
    sessions.start(&sid, T);
    assert!(!sessions.valid(&sid, T + ADMIN_SESSION_SECONDS + 1.0));
}

#[test]
fn repeated_failures_block_an_address_for_a_while() {
    let mut attempts = Attempts::new();
    for _ in 0..MAX_FAILED_ATTEMPTS {
        assert!(!attempts.blocked("1.2.3.4", T));
        attempts.fail("1.2.3.4", T);
    }
    assert!(attempts.blocked("1.2.3.4", T));
    assert!(!attempts.blocked("5.6.7.8", T));
    assert!(!attempts.blocked("1.2.3.4", T + FAILED_WINDOW_SECONDS + 1.0));
}

#[test]
fn a_setup_key_expires_unused() {
    let mut relay = Pool::new(cfg());
    let token = format!("csm_{}", protocol::token_urlsafe(32));
    let id = relay
        .add_consumer("csm_1", "c", digest(&token), Budget::default(), None, T)
        .id
        .clone();
    let later = T + relay.cfg.setup_key_seconds + 1.0;
    let secret = protocol::token_urlsafe(32);
    assert_eq!(
        relay.enroll(
            &digest(&token),
            "ip",
            later,
            "dev_1",
            Secret::new(secret.clone())
        ),
        Enrolled::Expired(id.clone())
    );
    assert_eq!(
        relay.enroll(
            &digest(&token),
            "ip",
            T,
            "dev_1",
            Secret::new(secret.clone())
        ),
        Enrolled::Bound(id.clone(), "dev_1".into())
    );
    assert_eq!(secret.len(), 43);
    assert_eq!(
        relay
            .consumer(&id)
            .unwrap()
            .device
            .as_ref()
            .unwrap()
            .secret
            .expose(),
        secret
    );
    assert_eq!(
        relay.enroll(&digest(&token), "ip", T, "dev_2", Secret::new("x")),
        Enrolled::Used(id)
    );
}

// --- Ceiling ---------------------------------------------------------------------------
// The account's own total use caps the relay, whatever the share says.

fn plain_donor(id: &str, shares: &[(Provider, f64, f64)]) -> Donor {
    let shares = shares
        .iter()
        .map(|(p, h, w)| (*p, BTreeMap::from([(H5, *h), (WEEK, *w)])))
        .collect();
    let mut d = Donor::new(id, id, "sha", 0.0, shares);
    d.last_seen = T;
    d
}

#[test]
fn no_new_work_at_or_above_the_ceiling_in_either_window() {
    let cfg = cfg();
    let mut a = plain_donor("a", &[(CODEX, 20.0, 20.0)]);
    a.note_quota(CODEX, &quota(Some(85.0), None, Some(40.0)), T);
    assert!(a.eligible(&cfg, CODEX, T));
    a.note_quota(
        CODEX,
        &quota(Some(cfg.account_ceiling), None, Some(40.0)),
        T,
    );
    assert_eq!(
        a.provider_state(&cfg, CODEX, T, false),
        ProviderState::Ceiling
    );
    assert!(a.donated(CODEX, H5, T) < a.share(CODEX, H5)); // the share alone would allow it
    let mut b = plain_donor("b", &[(CODEX, 20.0, 20.0)]);
    b.note_quota(CODEX, &quota(Some(10.0), None, Some(95.0)), T);
    assert_eq!(rt(&[&a, &b], None, T), want(None, None));
    assert_eq!(
        (a.state(&cfg, T), b.state(&cfg, T)),
        (DonorState::Ceiling, DonorState::Ceiling)
    ); // the owner, not the relay
}

#[test]
fn a_donor_out_of_share_is_exhausted_not_at_ceiling() {
    let mut a = plain_donor("a", &[(CODEX, 20.0, 20.0), (CLAUDE, 20.0, 20.0)]);
    a.note_quota(CODEX, &quota(Some(95.0), None, None), T);
    a.note_quota(CLAUDE, &quota(Some(10.0), None, None), T);
    a.note_quota(CLAUDE, &quota(Some(31.0), None, None), T + 1.0); // 21 points: its share is used
    assert_eq!(a.state(&cfg(), T + 1.0), DonorState::Exhausted);
}

#[test]
fn the_ceiling_counts_what_is_still_running() {
    let mut a = plain_donor("a", &[(CODEX, 50.0, 50.0)]);
    a.note_quota(CODEX, &quota(Some(88.0), None, None), T);
    a.inflight.insert(CODEX, 3.0 * COLD_TOKENS_PER_PCT); // about 3 points on the way
    assert_eq!(
        a.provider_state(&cfg(), CODEX, T, false),
        ProviderState::Ceiling
    );
}

#[test]
fn the_ceiling_is_part_of_the_state() {
    let snap = pool(vec![donor("a")]).snapshot(T);
    assert_eq!(
        snap["gateway"]["policy"]["account_ceiling"],
        cfg().account_ceiling
    );
}

// --- Estimate --------------------------------------------------------------------------
// Requests in flight and use not yet reported count against the share.

fn reading(d: &mut Donor, pct: f64, t: f64) {
    d.note_quota(CODEX, &quota(Some(pct), None, None), t);
}

fn fresh(share: f64) -> Donor {
    plain_donor("a", &[(CODEX, share, 100.0)])
}

/// 14 points donated, at 150000 / (14 + 1) = 10000 tokens a point; 6 points left. The second
/// reading, at the returned t + 3, came well after those tokens finished.
fn warm() -> (Donor, f64) {
    let mut d = fresh(20.0);
    let mut t = T - METER_LAG_SECONDS;
    reading(&mut d, 10.0, t);
    d.note_sent(CODEX, 150000.0, t + 1.0, t + 2.0);
    t += METER_LAG_SECONDS;
    reading(&mut d, 24.0, t + 3.0);
    (d, t)
}

fn w5(d: &Donor) -> &WindowState {
    &d.windows[&CODEX][&H5]
}

#[test]
fn before_any_step_one_point_is_worth_at_least_what_was_sent() {
    let (mut d, t) = (fresh(20.0), T);
    reading(&mut d, 10.0, t);
    assert_eq!(d.tokens_per_pct(CODEX, H5, t), COLD_TOKENS_PER_PCT);
    d.note_sent(CODEX, 40000.0, t + 1.0, t + 2.0);
    reading(&mut d, 10.0, t + 3.0);
    assert_eq!(d.tokens_per_pct(CODEX, H5, t + 3.0), 40000.0);
}

#[test]
fn steps_give_a_low_estimate() {
    let (mut d, t) = (fresh(20.0), T);
    reading(&mut d, 10.0, t);
    d.note_sent(CODEX, 300000.0, t + 1.0, t + 2.0);
    reading(&mut d, 13.0, t + 3.0);
    assert_eq!(d.tokens_per_pct(CODEX, H5, t + 3.0), 300000.0 / 4.0); // rounding: up to 4 points
}

#[test]
fn a_small_bound_never_goes_below_the_cold_assumption() {
    let (mut d, t) = (fresh(20.0), T);
    reading(&mut d, 10.0, t);
    d.note_sent(CODEX, 4000.0, t + 1.0, t + 2.0);
    reading(&mut d, 11.0, t + 3.0); // 4000 / 2 is a true bound, but a weak one
    assert_eq!(d.tokens_per_pct(CODEX, H5, t + 3.0), COLD_TOKENS_PER_PCT);
}

#[test]
fn a_bound_over_many_points_may_go_below_the_cold_assumption() {
    let (mut d, t) = (fresh(20.0), T);
    reading(&mut d, 10.0, t);
    d.note_sent(CODEX, 30000.0, t + 1.0, t + 2.0);
    reading(&mut d, 20.0, t + 3.0); // a small account: 10 points for 30000 tokens
    approx(d.tokens_per_pct(CODEX, H5, t + 3.0), 30000.0 / 11.0);
}

#[test]
fn the_best_bound_of_any_reading_is_kept() {
    let (mut d, t) = (fresh(20.0), T);
    reading(&mut d, 10.0, t);
    d.note_sent(CODEX, 300000.0, t + 1.0, t + 2.0);
    reading(&mut d, 10.0, t + 3.0); // 300000 tokens moved it by less than a point
    d.note_sent(CODEX, 10000.0, t + 4.0, t + 5.0);
    reading(&mut d, 11.0, t + 6.0); // 310000 / 2 alone would say 155000
    assert_eq!(d.tokens_per_pct(CODEX, H5, t + 6.0), 300000.0);
}

#[test]
fn a_later_reading_can_be_the_base() {
    let (mut d, t) = (fresh(20.0), T);
    reading(&mut d, 10.0, t);
    d.note_sent(CODEX, 210000.0, t - 5.0, t + 2.0); // running at the first reading: left out
    reading(&mut d, 17.0, t + 3.0);
    d.note_sent(CODEX, 60000.0, t + 4.0, t + 5.0);
    reading(&mut d, 18.0, t + 6.0); // from 17: 60000 / 2; from 10 it would be 60000 / 9
    assert_eq!(d.tokens_per_pct(CODEX, H5, t + 6.0), 30000.0);
}

#[test]
fn the_owners_own_use_only_lowers_the_estimate() {
    let (mut d, t) = (fresh(20.0), T);
    reading(&mut d, 10.0, t);
    d.note_sent(CODEX, 300000.0, t + 1.0, t + 2.0);
    reading(&mut d, 20.0, t + 3.0); // the owner used 7 points meanwhile
    assert!(d.tokens_per_pct(CODEX, H5, t + 3.0) < 300000.0 / 4.0);
}

#[test]
fn requests_started_before_the_first_reading_count_on_top() {
    let (mut d, t) = (fresh(20.0), T);
    reading(&mut d, 10.0, t);
    d.note_sent(CODEX, 30000.0, t - 5.0, t + 2.0); // may already be in the first reading
    reading(&mut d, 13.0, t + 3.0);
    let w = w5(&d);
    assert_eq!((w.pre, w.recent.clone()), (30000.0, vec![]));
}

#[test]
fn running_and_unreported_tokens_count_against_the_share() {
    let cfg = cfg();
    let (mut d, t) = warm();
    approx(d.tokens_per_pct(CODEX, H5, t + 3.0), 10000.0);
    d.note_sent(CODEX, 20000.0, t + 4.0, t + 5.0); // finished, not yet in a reading
    approx(d.predicted(CODEX, H5, t + 5.0, false).0, 14.0 + 2.0); // idle: still counted
    d.inflight.insert(CODEX, 25000.0);
    approx(d.predicted(CODEX, H5, t + 5.0, false).0, 14.0 + 4.5);
    assert_eq!(
        d.provider_state(&cfg, CODEX, t + 5.0, false),
        ProviderState::Ok
    );
    d.inflight.insert(CODEX, 45000.0);
    assert_eq!(
        d.provider_state(&cfg, CODEX, t + 5.0, false),
        ProviderState::Exhausted
    );
}

#[test]
fn a_later_reading_retires_what_finished_well_before_it() {
    let (mut d, t) = warm();
    d.note_sent(CODEX, 20000.0, t + 4.0, t + 5.0);
    reading(&mut d, 24.0, t + 5.0 + METER_LAG_SECONDS - 1.0); // may not be metered yet
    assert!(d.predicted(CODEX, H5, t + 20.0, false).0 > 14.5);
    reading(&mut d, 24.0, t + 6.0 + METER_LAG_SECONDS); // in it, or under a point
    approx(d.predicted(CODEX, H5, t + 20.0, false).0, 14.0);
}

#[test]
fn a_cold_start_with_concurrent_requests_does_not_bench_the_donor() {
    // Plan-sized account; two large first requests run together, then small turns.
    let (mut d, t) = (fresh(20.0), T);
    reading(&mut d, 0.0, t); // came with the first answer
    d.note_sent(CODEX, 22000.0, t - 1.0, t + 1.0); // both were running at that reading
    d.note_sent(CODEX, 22000.0, t - 1.0, t + 1.0);
    for n in 0..4 {
        d.note_sent(CODEX, 2000.0, t + 2.0 + n as f64, t + 3.0 + n as f64);
    }
    reading(&mut d, 1.0, t + 8.0); // the percent ticked
    for n in 0..4 {
        d.note_sent(CODEX, 2000.0, t + 9.0 + n as f64, t + 10.0 + n as f64);
    }
    reading(&mut d, 1.0, t + 30.0); // a later reading, no tick
    let (expected, _) = d.predicted(CODEX, H5, t + 30.0, false);
    // Reported 1 point; the two first requests still count (44000 tokens, at most 8.8 points
    // at the cold rate), the small turns no longer do.
    assert!(expected <= 1.0 + 44000.0 / COLD_TOKENS_PER_PCT);
    assert_eq!(
        d.provider_state(&cfg(), CODEX, t + 30.0, false),
        ProviderState::Ok
    );
}

#[test]
fn a_lapsed_guess_stays_lapsed_after_the_next_reading() {
    let cfg = cfg();
    let (mut d, t) = warm();
    d.note_sent(CODEX, 30000.0, t - 10.0, t + 2.0); // running at the first reading: "pre"
    d.note_sent(CODEX, 40000.0, t + 4.0, t + 5.0); // 7 points by the estimate: over the share
    assert_eq!(
        d.provider_state(&cfg, CODEX, t + 5.0, false),
        ProviderState::Exhausted
    );
    let later = t + 4.0 + GUESS_SECONDS;
    assert_eq!(
        d.provider_state(&cfg, CODEX, later, false),
        ProviderState::Ok
    ); // no reading since: try again
    d.inflight.insert(CODEX, 100.0);
    assert_eq!(
        d.provider_state(&cfg, CODEX, later, false),
        ProviderState::Exhausted
    ); // running: guess counts
    reading(&mut d, 25.0, later + 1.0); // the request it let through answers
    d.inflight.insert(CODEX, 0.0);
    approx(d.predicted(CODEX, H5, later + 2.0, false).0, 15.0);
    assert_eq!(
        d.provider_state(&cfg, CODEX, later + 2.0, false),
        ProviderState::Ok
    );
}

#[test]
fn a_request_must_fit_beside_what_runs_unless_nothing_runs() {
    let (mut d, t) = warm();
    assert!(d.fits(CODEX, 500000.0, t + 3.0)); // idle: one request may always start
    d.inflight.insert(CODEX, 20000.0);
    assert!(d.fits(CODEX, 40000.0, t + 3.0));
    assert!(!d.fits(CODEX, 40001.0, t + 3.0));
}

#[test]
fn a_request_waits_for_a_donor_kept_out_only_by_what_it_runs() {
    let cfg = cfg();
    let (mut d, t) = warm();
    d.inflight.insert(CODEX, 90000.0);
    assert!(!d.eligible(&cfg, CODEX, t + 3.0));
    assert!(d.eligible_soon(&cfg, CODEX, t + 3.0));
    assert_eq!(rt(&[&d], None, t + 3.0), want(None, Some("queued")));
    reading(&mut d, 31.0, t + 4.0); // the share is used up as reported
    assert_eq!(rt(&[&d], None, t + 4.0), want(None, None));
}

#[test]
fn a_window_that_resets_starts_from_nothing() {
    let (mut d, t) = warm();
    reading(&mut d, 2.0, t + 4.0); // far below the last reading: a new window
    let w = w5(&d);
    assert_eq!((w.base, w.recent.clone(), w.pre), (2.0, vec![], 0.0));
    assert_eq!(d.tokens_per_pct(CODEX, H5, t + 4.0), COLD_TOKENS_PER_PCT);
}

#[test]
fn share_overshoot_is_prevented_while_requests_really_run() {
    let (mut d, _) = warm();
    d.slots = 8;
    let mut relay = pool(vec![d]);
    let c = consumer("c");
    for n in 0..4 {
        relay.submit(
            job(&c, CODEX, "/responses", &format!("s{n}"), 80000, false),
            T,
        );
    }
    let mut taken = Vec::new();
    while let Some(id) = relay.next_for("a", T) {
        let j = relay.job_mut(&id).unwrap();
        j.claimed = true;
        let cost = j.reserved.as_ref().unwrap().1;
        *relay
            .donor_mut("a")
            .unwrap()
            .inflight
            .entry(CODEX)
            .or_insert(0.0) += cost;
        taken.push(id);
    }
    assert_eq!(taken.len(), 3); // 20000 tokens (2 points) each: a fourth would pass the share
    assert!(relay.donor("a").unwrap().predicted(CODEX, H5, T, false).0 <= 20.0);
}

// --- Models ----------------------------------------------------------------------------

fn s(v: &str) -> Json {
    Json::Str(v.to_string())
}

#[test]
fn each_agent_only_takes_its_own_providers_models() {
    for model in ["gpt-6.1-sol", "gpt-5-codex", "o3", "codex-mini-latest"] {
        assert!(model_allowed(CODEX, Some(&s(model))), "{model}");
        assert!(!model_allowed(CLAUDE, Some(&s(model))), "{model}");
    }
    for model in ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"] {
        assert!(model_allowed(CLAUDE, Some(&s(model))), "{model}");
        assert!(!model_allowed(CODEX, Some(&s(model))), "{model}");
    }
}

#[test]
fn missing_or_odd_models_are_refused() {
    let odd = [
        None,
        Some(s("")),
        Some(Json::Int(policy::json::Int::from_i64(42))),
        Some(s("anthropic/claude-opus-5-5")),
        Some(s("claude-opus-5-5 gpt-6")),
    ];
    for model in &odd {
        assert!(!model_allowed(CODEX, model.as_ref()), "{model:?}");
        assert!(!model_allowed(CLAUDE, model.as_ref()), "{model:?}");
    }
    // PORTING: server.py refused "gpt" on both routes. Under the v2 model rule the Codex route
    // takes any well-formed name that is not a Claude model, so "gpt" passes there.
    assert!(model_allowed(CODEX, Some(&s("gpt"))));
    assert!(!model_allowed(CLAUDE, Some(&s("gpt"))));
}

// --- Reshaping -------------------------------------------------------------------------

#[test]
fn body_is_reencoded_from_what_was_checked() {
    let (parsed, out) =
        canonical_body(b"{ \"model\" : \"gpt-6.1-sol\",\n \"input\": [\"\\u00e9\"] }").unwrap();
    assert_eq!(parsed.get("model"), Some(&s("gpt-6.1-sol")));
    assert_eq!(
        out,
        br#"{"model":"gpt-6.1-sol","input":["\u00e9"]}"#.to_vec()
    );
}

#[test]
fn ambiguous_bodies_are_refused() {
    let raws: [&[u8]; 5] = [
        br#"{"model":"gpt-6","model":"claude-opus-5-5"}"#,
        br#"{"a":{"x":1,"x":2}}"#,
        br#"{"model":"gpt-6","t":Infinity}"#,
        br#"["gpt-6"]"#,
        br#"{"model":"gpt-6"} trailing"#,
    ];
    for raw in raws {
        assert!(
            canonical_body(raw).is_err(),
            "{}",
            String::from_utf8_lossy(raw)
        );
    }
}

#[test]
fn client_must_match_the_route() {
    let cfg = cfg();
    let codex = [
        ("originator", "codex_cli_rs"),
        ("user-agent", "codex_cli_rs/0.164.0 (Mac OS)"),
    ];
    let claude = [
        ("user-agent", "claude-cli/2.1.310 (external, cli)"),
        ("x-app", "cli"),
    ];
    assert!(client_allowed(&cfg, CODEX, &codex));
    assert!(client_allowed(
        &cfg,
        CODEX,
        &[
            ("originator", "codex-tui"),
            ("user-agent", "codex-tui/0.164.0 (Ubuntu)")
        ]
    ));
    assert!(client_allowed(&cfg, CLAUDE, &claude));
    assert!(!client_allowed(&cfg, CODEX, &claude));
    assert!(!client_allowed(&cfg, CLAUDE, &codex));
    assert!(!client_allowed(
        &cfg,
        CODEX,
        &[("originator", "codex_exec"), ("user-agent", "curl/8")]
    ));
}

#[test]
fn named_codex_apps() {
    // Apps that run `codex app-server` send their own name; only names in RELAY_CODEX_CLIENTS pass.
    let t3 = [
        ("originator", "T3 Code"),
        (
            "user-agent",
            "T3 Code/0.170.0 (Debian 12.0.0; aarch64) unknown (T3 Code; 1)",
        ),
    ];
    assert!(!client_allowed(&cfg(), CODEX, &t3));
    let cfg = Config {
        codex_clients: vec!["T3 Code".into()],
        ..cfg()
    };
    assert!(client_allowed(&cfg, CODEX, &t3));
    assert!(!client_allowed(
        &cfg,
        CODEX,
        &[t3[0], ("user-agent", "curl/8")]
    ));
    assert!(!client_allowed(
        &cfg,
        CODEX,
        &[("originator", "T3"), ("user-agent", "T3/1")]
    ));
    assert!(!client_allowed(&cfg, CLAUDE, &t3));
}

// --- Policy ----------------------------------------------------------------------------
// What a modified client can send. It gets what the gateway allows, not what it asks for.

/// `{"model": "claude-opus-5-5", "max_tokens": 1000, "messages": [], **extra}`.
fn claude_body(max_tokens: &str, extra: &str) -> Object {
    let extra = if extra.is_empty() {
        String::new()
    } else {
        format!(", {extra}")
    };
    obj(&format!(
        r#"{{"model": "claude-opus-5-5", "max_tokens": {max_tokens}, "messages": []{extra}}}"#
    ))
}

#[test]
fn unknown_fields_are_refused() {
    let cfg = cfg();
    assert!(apply_policy(
        &cfg,
        CLAUDE,
        "/v1/messages",
        &mut claude_body("1000", r#""mcp_servers": []"#)
    )
    .is_err());
    let mut body = obj(r#"{"model": "gpt-6.1-sol", "stream": true, "background": true}"#);
    assert!(apply_policy(&cfg, CODEX, "/responses", &mut body).is_err());
}

#[test]
fn claude_codes_safeguards_field_is_relayed() {
    let extra = r#""safeguards": [{"type": "cyber", "classifier_context": "session"}]"#;
    let mut body = claude_body("1000", extra);
    assert!(apply_policy(&cfg(), CLAUDE, "/v1/messages", &mut body).is_ok());
    assert_eq!(
        body.get("safeguards").unwrap().dumps(),
        r#"[{"type":"cyber","classifier_context":"session"}]"#
    );
    // Codex has no such field.
    let mut body = obj(r#"{"model": "gpt-6.1-sol", "stream": true, "safeguards": []}"#);
    assert!(apply_policy(&cfg(), CODEX, "/responses", &mut body).is_err());
}

#[test]
fn nothing_is_capped_by_default() {
    let mut body = claude_body("500000", r#""output_config": {"effort": "max"}"#);
    assert_eq!(
        apply_policy(&cfg(), CLAUDE, "/v1/messages", &mut body).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(body.get("max_tokens").unwrap().dumps(), "500000");
    assert_eq!(
        body.get("output_config")
            .unwrap()
            .as_object()
            .unwrap()
            .get("effort"),
        Some(&s("max"))
    );
}

#[test]
fn caps_are_applied() {
    let cfg = Config {
        max_output_tokens: 64000,
        max_effort: "high".into(),
        ..cfg()
    };
    let mut body = claude_body(
        "500000",
        r#""output_config": {"effort": "max"}, "thinking": {"type": "enabled", "budget_tokens": 400000}"#,
    );
    let adjusted = apply_policy(&cfg, CLAUDE, "/v1/messages", &mut body).unwrap();
    let int = |j: &Json| j.py_int().unwrap().to_i64().unwrap();
    assert_eq!(int(body.get("max_tokens").unwrap()), 64000);
    assert_eq!(
        body.get("output_config")
            .unwrap()
            .as_object()
            .unwrap()
            .get("effort"),
        Some(&s("high"))
    );
    let budget = int(body
        .get("thinking")
        .unwrap()
        .as_object()
        .unwrap()
        .get("budget_tokens")
        .unwrap());
    assert!(budget < int(body.get("max_tokens").unwrap()));
    assert!(!adjusted.is_empty());
}

#[test]
fn values_within_the_caps_are_left_alone() {
    let mut body = claude_body("1000", r#""output_config": {"effort": "low"}"#);
    assert_eq!(
        apply_policy(&cfg(), CLAUDE, "/v1/messages", &mut body).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        body.get("output_config")
            .unwrap()
            .as_object()
            .unwrap()
            .get("effort"),
        Some(&s("low"))
    );
}

#[test]
fn codex_storage_and_priority_tier_are_decided_by_the_gateway() {
    let mut body = obj(
        r#"{"model": "gpt-6.1-sol", "stream": true, "store": true, "service_tier": "priority"}"#,
    );
    apply_policy(&cfg(), CODEX, "/responses", &mut body).unwrap();
    assert_eq!(body.get("store"), Some(&Json::Bool(false)));
    assert!(!body.contains_key("service_tier"));
}

#[test]
fn hosted_tools_beyond_search_are_refused() {
    let cfg = cfg();
    for tool in [
        r#"{"type": "code_execution_20250825", "name": "x"}"#,
        r#"{"type": "mcp_toolset"}"#,
        r#"{"type": 5}"#,
    ] {
        let mut body = claude_body("1000", &format!(r#""tools": [{tool}]"#));
        assert!(
            apply_policy(&cfg, CLAUDE, "/v1/messages", &mut body).is_err(),
            "{tool}"
        );
    }
    let mut body = claude_body(
        "1000",
        r#""tools": [{"name": "Bash", "input_schema": {}}, {"type": "web_search_20250305", "name": "web_search"}]"#,
    );
    apply_policy(&cfg, CLAUDE, "/v1/messages", &mut body).unwrap();
}

// --- Budgets ---------------------------------------------------------------------------

#[test]
fn usage_counts_against_the_hour_and_the_day() {
    let mut c = consumer("c");
    c.budget = Budget {
        hour: 100,
        day: 150,
        parallel: 1,
    };
    c.note_usage(T - 7200.0, 90.0);
    assert_eq!(c.over_budget(T), None);
    c.note_usage(T, 60.0);
    assert_eq!(c.over_budget(T), Some(BudgetWindow::Day));
    assert_eq!(c.used(BudgetWindow::Hour, T), 60);
}

#[test]
fn usage_older_than_a_day_is_dropped() {
    let mut c = consumer("c");
    c.note_usage(T - 90000.0, 1e9);
    c.note_usage(T, 1.0);
    assert_eq!(c.used(BudgetWindow::Day, T), 1);
}

#[test]
fn codex_accounts_on_one_device_keep_separate_shares_benches_and_pins() {
    let base = donor_with("mine", 12.0, 1.0, &[CODEX], 4);
    let mut extra = donor_with("extra", 26.0, 2.0, &[CODEX], 4);
    extra.account_of = Some(base.id.clone());
    let mut relay = pool(vec![base, extra]);
    let c = consumer("other");
    let submit = |p: &mut Pool, c, session| p.add_job(slot_job(c, session));

    let first = submit(&mut relay, &c, "keep");
    assert_eq!(relay.assign(&first, T), Some(How::New));
    assert_eq!(donor_of(&relay, &first).as_deref(), Some("extra"));
    assert_eq!(relay.donor("mine").unwrap().share(CODEX, H5), 12.0);
    assert_eq!(relay.donor("extra").unwrap().share(CODEX, H5), 26.0);

    let next = submit(&mut relay, &c, "keep");
    assert_eq!(relay.assign(&next, T), Some(How::Pinned));
    assert_eq!(donor_of(&relay, &next).as_deref(), Some("extra"));
    assert!(relay.bench("extra", CODEX, &Meta::new(), T).unwrap() > T);
    assert!(relay.donor("mine").unwrap().limited_until.is_empty());

    let after = submit(&mut relay, &c, "keep");
    assert_eq!(relay.assign(&after, T), Some(How::Switched));
    assert_eq!(donor_of(&relay, &after).as_deref(), Some("mine"));

    let base = donor("mine");
    let mut extra = donor("extra");
    extra.account_of = Some(base.id.clone());
    let mut relay = pool(vec![base, extra]);
    let own = submit(&mut relay, &me(), "own");
    assert_eq!(relay.assign(&own, T), None);
    relay.waiting.push_back(own);
    assert_eq!(relay.next_for("extra", T + 1.0), None);
    let mut other_device = slot_job(&c, "same-person");
    other_device.own_donors = vec!["mine".into()];
    let own = relay.add_job(other_device);
    assert_eq!(relay.assign(&own, T), None);
}
