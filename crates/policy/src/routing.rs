//! `route()`, `donor_fault()`, `Session` and `Job` from server.py.

use crate::config::Config;
use crate::consts::*;
use crate::consumer::Consumer;
use crate::donor::Donor;
use crate::request::{request_cost, Mark};
use provider::{Meta, Provider};
use std::collections::HashMap;

/// How a request was routed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// Stays on its session's donor.
    Pinned,
    /// A new session.
    New,
    /// Its donor could no longer take it.
    Switched,
    /// An idle session moved to a much less loaded donor.
    Rebalanced,
    /// Every eligible donor is full: it waits in the shared queue.
    Queued,
}

impl How {
    pub fn as_str(self) -> &'static str {
        match self {
            How::Pinned => "pinned",
            How::New => "new",
            How::Switched => "switched",
            How::Rebalanced => "rebalanced",
            How::Queued => "queued",
        }
    }
}

/// Choose the donor for a request: keep the cache where there is one, else share the load
/// fairly. The rules, and the reasons for them, are server.py's `route()` docstring.
///
/// Returns `(donor, how)`: pinned, new, switched or rebalanced with a donor; `(None, Queued)`
/// when every eligible donor is full, or the only donors left are kept out by the expected cost
/// of what they run; `(None, None)` when no donor can take it. `cached` maps donor id to the
/// tokens of this prompt that donor has cached. Ties keep the first donor in `donors`.
#[allow(clippy::too_many_arguments)]
pub fn route<'a>(
    cfg: &Config,
    donors: &[&'a Donor],
    pinned: Option<&'a Donor>,
    t: f64,
    provider: Provider,
    size: f64,
    cached: &HashMap<String, f64>,
    idle: bool,
) -> (Option<&'a Donor>, Option<How>) {
    let cost = |d: &Donor| request_cost(cfg, size, cached.get(&d.id).copied().unwrap_or(0.0));
    let score =
        |d: &Donor| (d.load(provider, t) + cost(d)) / d.headroom(provider, t, false).max(0.01);
    let keep = pinned.filter(|p| p.eligible(cfg, provider, t));
    if let (Some(p), false) = (keep, idle) {
        return (Some(p), Some(How::Pinned));
    }
    let candidates: Vec<&'a Donor> = donors
        .iter()
        .copied()
        .filter(|d| d.eligible(cfg, provider, t))
        .collect();
    if candidates.is_empty() {
        let soon = donors.iter().any(|d| d.eligible_soon(cfg, provider, t));
        return (None, soon.then_some(How::Queued));
    }
    let free: Vec<&'a Donor> = candidates
        .into_iter()
        .filter(|d| d.free_slots() > 0 && d.fits(provider, cost(d), t))
        .collect();
    if free.is_empty() {
        return match keep {
            Some(p) => (Some(p), Some(How::Pinned)),
            None => (None, Some(How::Queued)),
        };
    }
    // min() keeps the first of equal keys, as Python's does.
    let key = |d: &Donor| {
        (
            score(d),
            -d.headroom(provider, t, false),
            d.active_jobs as f64,
        )
    };
    let mut chosen = free[0];
    let mut best = key(chosen);
    for d in &free[1..] {
        let k = key(d);
        if k.partial_cmp(&best) == Some(std::cmp::Ordering::Less) {
            chosen = d;
            best = k;
        }
    }
    if let Some(p) = keep {
        if free.iter().any(|d| std::ptr::eq(*d, p)) && score(p) <= score(chosen) * REBALANCE_MARGIN
        {
            return (Some(p), Some(How::Pinned));
        }
        return (Some(chosen), Some(How::Rebalanced));
    }
    (
        Some(chosen),
        Some(if pinned.is_some() {
            How::Switched
        } else {
            How::New
        }),
    )
}

/// What a donor's first answer says about the donor rather than the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DonorFault {
    /// The owner paused the agent after the gateway sent the request.
    Paused,
    /// The account reached its limit (a provider 429, or the donor's own stop-at).
    Limit,
    /// The provider answered 401: always about the donor's login.
    LoginRejected,
    /// The provider answered 403: the login or the request; blamed once another donor served it.
    Forbidden,
    /// The donor could not read its login.
    LoginUnavailable,
    /// The donor could not reach the provider.
    Unreachable,
}

impl DonorFault {
    pub fn as_str(self) -> &'static str {
        match self {
            DonorFault::Paused => "paused",
            DonorFault::Limit => "limit",
            DonorFault::LoginRejected => "login_rejected",
            DonorFault::Forbidden => "forbidden",
            DonorFault::LoginUnavailable => "login_unavailable",
            DonorFault::Unreachable => "unreachable",
        }
    }
}

/// A provider outage is returned to the caller without penalizing or rotating accounts.
/// Legacy donors use an empty meta for their own 502/503 and include content-type upstream.
pub fn provider_failure(status: u16, meta: &Meta) -> bool {
    (500..600).contains(&status)
        && match meta.get("relay-reason").map(String::as_str) {
            Some("upstream_error") => true,
            None | Some("") => meta.contains_key("content-type") || !matches!(status, 502 | 503),
            _ => false,
        }
}

/// `donor_fault()`: older donors send 502/503 with no provider headers (no content-type),
/// which a provider's own answer always has.
pub fn donor_fault(status: u16, meta: &Meta) -> Option<DonorFault> {
    if provider_failure(status, meta) {
        return None;
    }
    let reason = meta.get("relay-reason").map(String::as_str);
    if status == 503 && reason == Some("donor_paused") {
        return Some(DonorFault::Paused);
    }
    if status == 429 && matches!(reason, Some("upstream_limit" | "donor_limit")) {
        return Some(DonorFault::Limit);
    }
    if status == 401 {
        return Some(DonorFault::LoginRejected);
    }
    if status == 403 {
        return Some(DonorFault::Forbidden);
    }
    let own = !meta.contains_key("content-type");
    let unreasoned = own && reason.is_none_or(str::is_empty);
    if status == 503 && (reason == Some("login_unavailable") || unreasoned) {
        return Some(DonorFault::LoginUnavailable);
    }
    if status == 502 && (reason == Some("unreachable") || unreasoned) {
        return Some(DonorFault::Unreachable);
    }
    None
}

/// A conversation (or sub-agent) and the donor holding its prompt cache.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub key: String,
    pub consumer_id: String,
    pub donor_id: String,
    pub provider: Provider,
    pub turns: i64,
    pub input_tokens: i64,
    pub cached_tokens: i64,
    pub output_tokens: i64,
    pub last_at: f64,
    /// A sub-agent of another session, routed on its own.
    pub sub: bool,
}

impl Session {
    pub fn public(&self) -> serde_json::Value {
        serde_json::json!({
            "key": crate::json::py_prefix(&self.key, 8), "consumer_id": self.consumer_id,
            "donor_id": self.donor_id, "provider": self.provider, "sub": self.sub, "turns": self.turns,
            "input_tokens": self.input_tokens, "cached_tokens": self.cached_tokens,
            "output_tokens": self.output_tokens, "last_at": self.last_at,
        })
    }
}

/// One consumer request, as the pool sees it. The gateway keeps the headers and body; the pool
/// needs only their size and prompt marks.
#[derive(Clone, Debug)]
pub struct Job {
    pub id: String,
    pub consumer_id: String,
    /// The consumer's own donor, never used for this request. Taken when the job is made.
    pub own_donor: Option<String>,
    /// The person's other donors (v2: the same person's other computers), never used either.
    /// The gateway fills it in; empty for v1 consumers.
    pub own_donors: Vec<String>,
    pub provider: Provider,
    /// Provider API path, for example `/v1/messages?beta=true`.
    pub path: String,
    pub session: String,
    pub sub: bool,
    /// Prompt prefix marks, from `prefix_chain()`.
    pub chain: Vec<(Mark, f64)>,
    /// Rough tokens in the prompt: body bytes / 4.
    pub size: f64,
    /// (donor id, tokens) counted as that donor's pending load.
    pub reserved: Option<(String, f64)>,
    /// Tokens counted in the claiming donor's inflight while it holds the job.
    pub held: f64,
    pub donor: Option<String>,
    pub claimed: bool,
    /// Waiting requests are served oldest first.
    pub arrived: f64,
    /// When it was queued on its current donor.
    pub placed_at: f64,
    pub claimed_at: f64,
    /// A donor this request must not go back to.
    pub avoid: Option<String>,
    /// What the gateway's policy changed in the request.
    pub adjusted: Vec<String>,
    pub cancelled: bool,
    /// The donor's first answer arrived.
    pub started: bool,
    pub status: u16,
    pub meta: Meta,
}

impl Job {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: impl Into<String>,
        consumer: &Consumer,
        provider: Provider,
        path: impl Into<String>,
        session: impl Into<String>,
        body_len: usize,
        sub: bool,
        t: f64,
    ) -> Job {
        Job {
            id: id.into(),
            consumer_id: consumer.id.clone(),
            own_donor: consumer.donor_id.clone(),
            own_donors: Vec::new(),
            provider,
            path: path.into(),
            session: session.into(),
            sub,
            chain: Vec::new(),
            size: body_len as f64 / 4.0,
            reserved: None,
            held: 0.0,
            donor: None,
            claimed: false,
            arrived: t,
            placed_at: 0.0,
            claimed_at: 0.0,
            avoid: None,
            adjusted: Vec::new(),
            cancelled: false,
            started: false,
            status: 0,
            meta: Meta::new(),
        }
    }

    /// False for the donor it must not go back to, and for the consumer's own donors.
    pub fn may_use(&self, donor: &Donor) -> bool {
        let same_device = |id: &str| id == donor.id || donor.account_of.as_deref() == Some(id);
        self.avoid.as_deref() != Some(donor.id.as_str())
            && !self.own_donor.as_deref().is_some_and(same_device)
            && !self.own_donors.iter().any(|id| same_device(id))
    }

    /// Clears what the last donor answered, so the request can go to another one.
    pub fn reset(&mut self) {
        self.started = false;
        self.status = 0;
        self.meta.clear();
    }
}

/// Rank a recipient-specific circle offer without pretending it contains
/// authoritative account measurements. Lower is better, as in `route`.
pub fn peer_score(pinned: bool, size: f64, cached: f64, active: usize) -> (bool, u64) {
    let cost = request_cost(&Config::default(), size, cached);
    (!pinned, (cost * (active + 1) as f64) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_outages_are_neither_login_faults_nor_limits() {
        for status in [500, 502, 503, 504, 529] {
            for meta in [
                Meta::from([("content-type".into(), "application/json".into())]),
                Meta::from([("relay-reason".into(), "upstream_error".into())]),
            ] {
                assert!(provider_failure(status, &meta));
                assert_eq!(donor_fault(status, &meta), None);
            }
        }
        for status in [429, 502, 503] {
            assert!(!provider_failure(status, &Meta::new()));
        }
    }

    #[test]
    fn donor_fault_triggers_failover_on_502_unreachable_and_not_on_consumer_404() {
        let mut unreachable = Meta::new();
        unreachable.insert("relay-reason".into(), "unreachable".into());
        assert_eq!(
            donor_fault(502, &unreachable),
            Some(DonorFault::Unreachable)
        );
        assert_eq!(donor_fault(503, &unreachable), None);

        let mut not_found = Meta::new();
        not_found.insert("content-type".into(), "application/json".into());
        assert_eq!(donor_fault(404, &not_found), None);
        assert_eq!(donor_fault(400, &not_found), None);
    }
}
