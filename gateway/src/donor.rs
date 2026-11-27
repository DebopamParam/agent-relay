//! What a sharing device reports on the v2 socket.

use policy::{Config, Donor, Owner};
use provider::Provider;
use serde_json::{json, Value};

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
