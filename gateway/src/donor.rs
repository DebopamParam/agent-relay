//! What a sharing device reports on the v2 socket.

use policy::{Config, Donor, Owner};
use provider::Provider;
use serde_json::{json, Value};

pub fn apply_codex_usage(
    donor: &mut Donor,
    report: Option<&protocol::messages::CodexUsageReport>,
    t: f64,
) -> (bool, bool) {
    let changed = donor.codex_polling != report.is_some();
    donor.codex_polling = report.is_some();
    let sampled = report.and_then(|r| r.reading).is_some_and(|reading| {
        // Status is retried on reconnect and can carry an old sample. Never use a stale
        // report to clear a cooldown or let a client timestamp pin a window in the future.
        (t - provider::CODEX_USAGE_FRESH_SECONDS..=t + 30.0).contains(&reading.read_at)
            && donor.note_codex_usage(reading)
    });
    (changed || sampled, sampled)
}

pub fn apply_report(
    donor: &mut Donor,
    cfg: &Config,
    t: f64,
    mut logins: Vec<Provider>,
    slots: u32,
    owner: Value,
) -> bool {
    let was = donor.state(cfg, t);
    donor.beats = true;
    donor.last_seen = t;
    logins.sort_by_key(|p| p.as_str());
    logins.dedup();
    let changed = donor.note_logins(logins, t);
    donor.slots = i64::from(slots);

    let owner = if owner.is_null() {
        Some(Owner::default())
    } else {
        policy::parse_owner(&owner.to_string())
    };
    if let Some(owner) = owner.filter(|o| o != &donor.owner) {
        let view = owner.to_json();
        let limited: Vec<_> = owner.shares.keys().collect();
        tracing::info!(
            event = "donor_owner",
            donor = donor.id.as_str(),
            paused_json = %view["paused"],
            limited_json = %json!(limited),
        );
        donor.owner = owner;
        return true;
    }
    changed || was != donor.state(cfg, t)
}
