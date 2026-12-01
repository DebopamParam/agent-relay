//! A login kept out by old usage readings gets one request to refresh them. The provider
//! reports usage only in its answers, so without it a window that reset early (a banked
//! reset) kept the login out until the old window's end.

use policy::*;
use provider::Quota;
use std::collections::BTreeMap;

const T: f64 = 1_800_000_000.0;
const CODEX: Provider = Provider::Codex;

fn reading(week: f64, week_reset: f64) -> Quota {
    Quota {
        primary_pct: Some(0.0),
        primary_reset_at: Some(T + 4.0 * 3600.0),
        secondary_pct: Some(week),
        secondary_reset_at: Some(week_reset),
    }
}

/// A Codex login sharing 90% of each window whose weekly use read 90% (the ceiling) at `read`.
fn at_ceiling(read: f64) -> Donor {
    let shares = BTreeMap::from([(
        CODEX,
        BTreeMap::from([(Window::FiveHour, 90.0), (Window::Week, 90.0)]),
    )]);
    let mut d = Donor::new("d", "d", "sha", 0.0, shares);
    d.note_quota(CODEX, &reading(90.0, T + 42.0 * 3600.0), read);
    d.last_seen = T;
    d
}

#[test]
fn a_login_held_by_an_old_reading_takes_one_request_and_a_reset_shows_at_once() {
    let cfg = Config::default();
    let mut d = at_ceiling(T - 3600.0);
    assert_eq!(
        d.provider_state(&cfg, CODEX, T, false),
        ProviderState::Ceiling
    );
    assert!(
        d.eligible(&cfg, CODEX, T),
        "an hour-old reading may be stale"
    );

    // The request goes out; its answer shows the weekly window was reset (a banked reset).
    d.note_claimed(&cfg, CODEX, T);
    d.inflight.insert(CODEX, 1000.0);
    assert!(!d.eligible(&cfg, CODEX, T), "one try at a time");
    d.inflight.insert(CODEX, 0.0);
    d.note_quota(CODEX, &reading(28.0, T + 5.0 * 86400.0), T + 5.0);
    assert_eq!(
        d.provider_state(&cfg, CODEX, T + 5.0, false),
        ProviderState::Ok
    );
    assert!(d.eligible(&cfg, CODEX, T + 5.0));
    let week = &d.public(&cfg, T + 5.0)["providers"]["codex"]["donation"]["week"];
    assert_eq!(week["account_pct"], 28.0);
    assert_eq!(
        week["stops_at"], 90.0,
        "28% plus a 90% share, held at the 90% ceiling"
    );
}

#[test]
fn a_fresh_reading_at_the_ceiling_keeps_the_login_out() {
    let cfg = Config::default();
    let mut d = at_ceiling(T - 60.0);
    assert!(!d.eligible(&cfg, CODEX, T));
    d.last_seen = T + 301.0;
    assert!(
        d.eligible(&cfg, CODEX, T + 301.0),
        "the reading is old after five minutes"
    );
}

#[test]
fn each_try_that_finds_the_account_full_waits_twice_as_long_up_to_an_hour() {
    let cfg = Config::default();
    let mut d = at_ceiling(T - 3600.0);
    let mut t = T;
    let mut waits = Vec::new();
    for _ in 0..6 {
        assert!(d.eligible(&cfg, CODEX, t));
        d.note_claimed(&cfg, CODEX, t);
        // The answer reads the account as full again.
        d.note_quota(CODEX, &reading(90.0, T + 42.0 * 3600.0), t + 1.0);
        let mut next = t + 1.0;
        while !d.eligible(&cfg, CODEX, next) && next < t + 7200.0 {
            next += 1.0;
            d.last_seen = next; // the device stays connected
        }
        waits.push((next - t).round() as i64);
        t = next;
    }
    // The first: five minutes after the answer's reading, which came a second after the try.
    assert_eq!(waits, [302, 600, 1200, 2400, 3600, 3600]);
}

#[test]
fn a_paused_or_rate_limited_login_gets_no_try() {
    let cfg = Config::default();
    let mut d = at_ceiling(T - 3600.0);
    d.paused = true;
    assert!(!d.eligible(&cfg, CODEX, T));
    d.paused = false;
    d.limited_until.insert(CODEX, T + 60.0);
    assert!(!d.eligible(&cfg, CODEX, T));
}

#[test]
fn turned_off_as_in_v1() {
    let cfg = Config {
        probe_after_seconds: f64::INFINITY,
        ..Config::default()
    };
    assert!(!at_ceiling(T - 86400.0).eligible(&cfg, CODEX, T));
}

#[test]
fn a_zero_owner_share_stays_off_even_after_readings_age() {
    let mut donor = at_ceiling(T - 3600.0);
    donor
        .owner
        .shares
        .entry(CODEX)
        .or_default()
        .insert(Window::Week, 0.0);
    assert!(!donor.eligible(&Config::default(), CODEX, T));
}

#[test]
fn the_display_retains_the_last_report_while_routing_counts_work_in_flight() {
    let cfg = Config::default();
    let mut d = at_ceiling(T - 10.0);
    d.note_quota(CODEX, &reading(89.5, T + 42.0 * 3600.0), T);
    d.inflight.insert(CODEX, 10_000.0);
    let week = &d.public(&cfg, T)["providers"]["codex"]["donation"]["week"];
    assert_eq!(week["reported_pct"], 89.5);
    assert!(week["account_pct"].as_f64().unwrap() > 90.0);
    assert_eq!(week["account_ceiling"], cfg.account_ceiling);
}

fn endpoint(quota: Quota, read_at: f64, limit_reached: bool) -> provider::CodexUsageReading {
    provider::CodexUsageReading {
        quota,
        read_at,
        limit_reached,
    }
}

#[test]
fn polling_replaces_a_stale_high_reading_even_for_a_small_drop() {
    let cfg = Config::default();
    let mut d = at_ceiling(T - 3600.0);
    d.codex_polling = true;
    let quota = reading(89.5, T + 42.0 * 3600.0);
    assert!(d.note_codex_usage(endpoint(quota, T, false)));
    assert!(d.eligible(&cfg, CODEX, T));
    let week = d.current(CODEX, Window::Week, T).unwrap();
    assert_eq!(week.pct, 89.5);
    assert_eq!(week.read_at, Some(T));
    assert!(week.endpoint);
}

#[test]
fn an_early_reset_reopens_the_login_even_during_a_cooldown() {
    let cfg = Config::default();
    let mut d = at_ceiling(T - 60.0);
    d.codex_polling = true;
    d.limited_until.insert(CODEX, T + 3600.0);
    d.codex_benched_at = Some(T - 10.0);
    assert!(!d.eligible(&cfg, CODEX, T));
    let quota = reading(28.0, T + 7.0 * 86400.0);
    assert!(d.note_codex_usage(endpoint(quota, T, false)));
    assert!(d.eligible(&cfg, CODEX, T));
    let week = d.current(CODEX, Window::Week, T).unwrap();
    assert_eq!(week.base, 28.0);
    assert_eq!(week.reset_at, quota.secondary_reset_at);

    // A heartbeat may repeat a sample, but cannot clear a newer cooldown.
    d.codex_benched_at = Some(T + 1.0);
    d.limited_until.insert(CODEX, T + 300.0);
    assert!(!d.note_codex_usage(endpoint(quota, T, false)));
    assert!(!d.eligible(&cfg, CODEX, T + 1.0));
}

#[test]
fn a_stale_weekly_stop_expires_independently_of_other_readings() {
    let cfg = Config::default();
    let mut d = at_ceiling(T - 3600.0);
    d.codex_polling = true;
    d.note_quota(
        CODEX,
        &Quota {
            secondary_pct: None,
            ..reading(90.0, T + 1000.0)
        },
        T,
    );
    assert!(!d.probe_due(&cfg, CODEX, T));
    assert_eq!(d.provider_state(&cfg, CODEX, T, false), ProviderState::Ok);
    assert!(d.eligible(&cfg, CODEX, T));

    d.note_quota(CODEX, &reading(90.0, T + 1000.0), T + 1.0);
    assert!(!d.eligible(&cfg, CODEX, T + 1.0));
}

#[test]
fn an_in_flight_endpoint_read_cannot_replace_newer_response_headers() {
    let mut d = at_ceiling(T - 60.0);
    d.codex_polling = true;
    d.note_quota(CODEX, &reading(92.0, T + 42.0 * 3600.0), T + 1.0);
    d.note_codex_usage(endpoint(reading(28.0, T + 42.0 * 3600.0), T, false));
    let week = d.current(CODEX, Window::Week, T + 1.0).unwrap();
    assert_eq!(week.pct, 92.0);
    assert!(!week.endpoint);
}

#[test]
fn public_usage_explains_missing_windows_and_keeps_expired_readings_for_display() {
    let cfg = Config::default();
    let mut d = at_ceiling(T - 30.0);
    let mut quota = reading(90.0, T + 42.0 * 3600.0);
    quota.primary_reset_at = Some(T + 5.0);
    d.note_quota(CODEX, &quota, T);
    let view = d.public(&cfg, T + 5.0);
    let five = &view["providers"]["codex"]["donation"]["5h"];
    assert_eq!(five["reported_pct"], serde_json::Value::Null);
    assert_eq!(five["reset_at"], T + 5.0);
    assert_eq!(five["blocked_by"], "week");

    let view = d.public(&cfg, T + 43.0 * 3600.0);
    let five = &view["providers"]["codex"]["donation"]["5h"];
    assert_eq!(five["blocked_by"], serde_json::Value::Null);
    assert_eq!(five["reset_at"], T + 5.0);

    d.windows.clear();
    let view = d.public(&cfg, T);
    let five = &view["providers"]["codex"]["donation"]["5h"];
    assert_eq!(five["reading_source"], serde_json::Value::Null);
    assert_eq!(five["reset_at"], serde_json::Value::Null);
    assert_eq!(five["not_reported"], false);
    assert_eq!(five["has_reading"], false);

    quota.primary_pct = None;
    quota.primary_reset_at = None;
    quota.secondary_pct = Some(16.0);
    d.note_quota(CODEX, &quota, T);
    let view = d.public(&cfg, T);
    let five = &view["providers"]["codex"]["donation"]["5h"];
    assert_eq!(five["has_reading"], true);
    assert_eq!(five["reading_source"], serde_json::Value::Null);
    d.codex_polling = true;
    d.note_codex_usage(endpoint(quota, T + 1.0, false));
    let view = d.public(&cfg, T + 1.0);
    assert_eq!(
        view["providers"]["codex"]["donation"]["5h"]["not_reported"],
        true
    );
}
