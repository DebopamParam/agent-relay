//! What a sharing device reports on the v2 socket.

use policy::{Config, Donor, Owner, Window};
use provider::Provider;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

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

/// Arbitrates duplicate donor accounts in memory: when multiple connected devices actively donate
/// the same `(provider, normalized_email)` account, the earliest donor (`sharing_since`) stays
/// active and later donors are turned off (`ProviderState::Duplicate`). When the earliest donor
/// stops, pauses, disconnects, or loses its login, the next donor automatically takes over.
///
/// Returns the device IDs whose duplicate status changed so their sockets can receive an updated
/// `DonorView`. Emails stay strictly in memory and are never logged or written to disk.
pub fn reconcile_duplicates(inner: &mut crate::relay::Inner, now: f64) -> Vec<String> {
    // Map dispatched donor_id -> (device_id, per-provider normalized email).
    let mut dispatched: BTreeMap<String, (String, BTreeMap<Provider, String>)> = BTreeMap::new();
    for conn in inner.conns.values().filter(|c| c.share) {
        let Some(dev) = inner.v2.device(&conn.device_id) else {
            continue;
        };
        let Some(base) = dev.donor_id.as_deref() else {
            continue;
        };
        if conn.dispatches(base) {
            let mut emails = BTreeMap::new();
            for acc in dev.accounts.iter().filter(|a| a.key.is_none()) {
                if let Some(email) = acc
                    .email
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    emails.insert(acc.provider, email.to_ascii_lowercase());
                }
            }
            dispatched.insert(base.to_owned(), (dev.id.clone(), emails));
        }
        for acc in dev.accounts.iter().filter(|a| a.key.is_some()) {
            let donor_id = acc.donor_id(base);
            if !conn.dispatches(&donor_id) {
                continue;
            }
            let mut emails = BTreeMap::new();
            if let Some(email) = acc
                .email
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                emails.insert(acc.provider, email.to_ascii_lowercase());
            }
            dispatched.insert(donor_id, (dev.id.clone(), emails));
        }
    }

    for dev in &inner.v2.devices {
        let Some(base) = dev.donor_id.as_deref() else {
            continue;
        };
        for a in &dev.accounts {
            let id = a.donor_id(base);
            if inner
                .pool
                .donor(&id)
                .is_some_and(|d| d.hosted.contains_key(&a.provider))
            {
                let entry = dispatched
                    .entry(id)
                    .or_insert_with(|| (dev.id.clone(), BTreeMap::new()));
                if let Some(email) = &a.email {
                    entry.1.insert(a.provider, email.to_ascii_lowercase());
                }
            }
        }
    }
    // Update `sharing_since` on every donor and gather active (provider, email) contenders.
    struct Contender {
        healthy: bool,
        since: f64,
        donor_id: String,
    }
    let mut groups: BTreeMap<(Provider, String), Vec<Contender>> = BTreeMap::new();
    for donor in &mut inner.pool.donors {
        let entry = dispatched.get(&donor.id);
        let online = entry.is_some() && donor.alive(now);
        for p in Provider::ALL {
            let hosted = donor.hosted.contains_key(&p);
            let actively_donating = (online || hosted)
                && donor.available(p, now)
                && !donor.paused
                && !donor.owner_paused(p)
                && donor.shares.contains_key(&p)
                && Window::ALL.iter().all(|w| donor.share(p, *w) > 0.0)
                && (hosted || donor.logins.as_ref().is_some_and(|l| l.contains(&p)));
            if actively_donating {
                let since = *donor.sharing_since.entry(p).or_insert(now);
                let healthy = donor.duplicate_healthy(p, now);
                if let Some((_, emails)) = entry {
                    if let Some(email) = emails.get(&p) {
                        groups
                            .entry((p, email.clone()))
                            .or_default()
                            .push(Contender {
                                healthy,
                                since,
                                donor_id: donor.id.clone(),
                            });
                    }
                }
            } else {
                donor.sharing_since.remove(&p);
            }
        }
    }

    // Earliest healthy donor wins and shadows all other contenders (including unhealthy ones).
    // If no contender is healthy yet (e.g. an older client is unreachable while a newer client
    // hasn't finished its initial quota poll), nobody shadows anyone so a healthy client can
    // complete its poll and take over.
    let mut shadowed: BTreeMap<String, BTreeSet<Provider>> = BTreeMap::new();
    for ((provider, _email), mut contenders) in groups {
        if contenders.len() <= 1 || !contenders.iter().any(|c| c.healthy) {
            continue;
        }
        contenders.sort_by(|a, b| {
            b.healthy
                .cmp(&a.healthy)
                .then_with(|| a.since.total_cmp(&b.since))
                .then_with(|| a.donor_id.cmp(&b.donor_id))
        });
        for c in contenders.into_iter().skip(1) {
            shadowed.entry(c.donor_id).or_default().insert(provider);
        }
    }

    let mut changed_devices = BTreeSet::new();
    for donor in &mut inner.pool.donors {
        let next = shadowed.remove(&donor.id).unwrap_or_default();
        if donor.duplicate != next {
            tracing::info!(
                event = "donor_duplicate_changed",
                donor = donor.id.as_str(),
                shadowed = next.len(),
            );
            donor.duplicate = next;
            if let Some((dev_id, _)) = dispatched.get(&donor.id) {
                changed_devices.insert(dev_id.clone());
            }
        }
    }
    changed_devices.into_iter().collect()
}
