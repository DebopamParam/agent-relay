//! What a sharing device reports about itself (`status` on the v2 socket): its logins, its
//! slots and its owner's settings.

use crate::relay::Relay;
use policy::consts::MAX_SLOTS;
use policy::Owner;
use serde_json::json;

/// A donor's report, from its `status` message: what it can serve, how many slots it
/// has, its owner's settings. None leaves a value as it was.
pub fn apply_report(
    relay: &Relay,
    donor_id: &str,
    logins: Option<Vec<provider::Provider>>,
    slots: Option<i64>,
    owner: Option<Owner>,
) {
    let t = crate::now();
    let mut notify = false;
    let mut dirty = false;
    let mut owner_log = None;
    {
        let mut inner = relay.lock();
        let pool = &mut inner.pool;
        let cfg = &pool.cfg;
        let Some(donor) = pool.donors.iter_mut().find(|d| d.id == donor_id) else {
            return;
        };
        let was = donor.state(cfg, t);
        donor.last_seen = t;
        if let Some(logins) = logins {
            if donor.note_logins(logins, t) {
                notify = true;
            }
        }
        if let Some(n) = slots {
            donor.slots = n.clamp(1, MAX_SLOTS);
        }
        if let Some(owner) = owner {
            if owner != donor.owner {
                let view = owner.to_json();
                let limited: Vec<&String> = view["shares"]
                    .as_object()
                    .map(|m| m.keys().collect())
                    .unwrap_or_default();
                owner_log = Some((view["paused"].to_string(), json!(limited).to_string()));
                donor.owner = owner;
                notify = true; // a resume or a higher limit can take waiting requests
                dirty = true;
            }
        }
        if donor.state(cfg, t) != was {
            dirty = true;
        }
    }
    if let Some((paused, limited)) = owner_log {
        tracing::info!(
            event = "donor_owner",
            donor = donor_id,
            paused_json = paused.as_str(),
            limited_json = limited.as_str()
        );
    }
    if notify {
        relay.notify_all();
    }
    if dirty {
        relay.mark_dirty();
    }
}
