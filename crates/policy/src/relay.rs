//! The pool core of server.py's `Relay`: donors, consumers, sessions and requests, and the
//! decisions that move requests between them. No locks, no persistence, no clock: the gateway
//! owns one `Pool` behind its own lock, passes the time, and saves what it needs.

use crate::config::Config;
use crate::consts::*;
use crate::consumer::{Budget, Consumer, Device, Limit};
use crate::donor::{Donor, FaultState};
use crate::request::request_cost;
use crate::routing::{route, How, Job, Session};
use provider::{quota_from_meta, Meta, Provider, Secret, Window};
use std::collections::{BTreeSet, HashMap, VecDeque};

/// Result of [`Pool::enroll`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Enrolled {
    /// No consumer has this setup key.
    Unknown,
    /// The key already enrolled a device.
    Used(String),
    /// The key expired unused.
    Expired(String),
    /// Bound: (consumer id, device id).
    Bound(String, String),
}

#[derive(Debug, Default)]
pub struct Pool {
    pub cfg: Config,
    /// In the order they were added: ties in routing go to the earlier donor.
    pub donors: Vec<Donor>,
    pub consumers: Vec<Consumer>,
    pub sessions: HashMap<String, Session>,
    pub jobs: HashMap<String, Job>,
    /// Ids of jobs a donor holds.
    pub claimed: BTreeSet<String>,
    /// Requests no donor has a slot for yet, oldest first.
    pub waiting: VecDeque<String>,
}

impl Pool {
    pub fn new(cfg: Config) -> Pool {
        Pool {
            cfg,
            ..Pool::default()
        }
    }

    pub fn donor(&self, id: &str) -> Option<&Donor> {
        self.donors.iter().find(|d| d.id == id)
    }

    pub fn donor_mut(&mut self, id: &str) -> Option<&mut Donor> {
        self.donors.iter_mut().find(|d| d.id == id)
    }

    pub fn consumer(&self, id: &str) -> Option<&Consumer> {
        self.consumers.iter().find(|c| c.id == id)
    }

    pub fn consumer_mut(&mut self, id: &str) -> Option<&mut Consumer> {
        self.consumers.iter_mut().find(|c| c.id == id)
    }

    pub fn job(&self, id: &str) -> Option<&Job> {
        self.jobs.get(id)
    }

    pub fn job_mut(&mut self, id: &str) -> Option<&mut Job> {
        self.jobs.get_mut(id)
    }

    /// `add_donor`: None when the pool is full (`RELAY_MAX_DONORS`).
    pub fn add_donor(&mut self, donor: Donor) -> Option<&Donor> {
        if self.cfg.max_donors != 0 && self.donors.len() >= self.cfg.max_donors {
            return None;
        }
        self.donors.push(donor);
        self.donors.last()
    }

    /// `add_consumer`: the caller makes the id and the setup key, and passes the key's digest.
    pub fn add_consumer(
        &mut self,
        id: impl Into<String>,
        name: impl Into<String>,
        token_sha: impl Into<String>,
        budget: Budget,
        donor_id: Option<String>,
        t: f64,
    ) -> &Consumer {
        let mut consumer = Consumer::new(id, name, token_sha, t);
        consumer.budget = budget;
        consumer.key_expires = Some((t + self.cfg.setup_key_seconds).round_ties_even());
        consumer.donor_id = donor_id;
        self.consumers.push(consumer);
        self.consumers.last().expect("just pushed")
    }

    /// The consumer whose setup key has this digest (compared in constant time).
    pub fn consumer_by_key(&self, token_sha: &str) -> Option<&Consumer> {
        // Every entry is compared, so the time does not tell which matched.
        let mut found = None;
        for c in &self.consumers {
            if crate::access::ct_eq(c.token_sha.as_bytes(), token_sha.as_bytes()) && found.is_none()
            {
                found = Some(c);
            }
        }
        found
    }

    /// `enroll`: binds a consumer to the device presenting its setup key. The key works once,
    /// and only until it expires. The caller makes the device id and secret.
    pub fn enroll(
        &mut self,
        token_sha: &str,
        ip: &str,
        t: f64,
        device_id: &str,
        secret: Secret,
    ) -> Enrolled {
        let Some(id) = self.consumer_by_key(token_sha).map(|c| c.id.clone()) else {
            return Enrolled::Unknown;
        };
        let consumer = self.consumer_mut(&id).expect("found above");
        if consumer.device.is_some() {
            return Enrolled::Used(id);
        }
        if consumer.key_expired(t) {
            return Enrolled::Expired(id);
        }
        consumer.device = Some(Device {
            id: device_id.to_string(),
            secret,
            bound_at: provider::py_round(t, 3),
            ip: ip.to_string(),
        });
        consumer.last_ip = Some(ip.to_string());
        Enrolled::Bound(id, device_id.to_string())
    }

    /// `reset_device`: revokes the bound device and takes a new setup key (its digest).
    pub fn reset_device(&mut self, consumer_id: &str, token_sha: &str, t: f64) -> bool {
        let seconds = self.cfg.setup_key_seconds;
        let Some(consumer) = self.consumer_mut(consumer_id) else {
            return false;
        };
        consumer.device = None;
        consumer.app = None;
        consumer.token_sha = token_sha.to_string();
        consumer.key_expires = Some((t + seconds).round_ties_even());
        true
    }

    /// The consumer bound to this device id, compared in constant time.
    pub fn consumer_by_device(&self, device_id: &str) -> Option<&Consumer> {
        let mut found = None;
        for c in &self.consumers {
            if let Some(d) = &c.device {
                if crate::access::ct_eq(d.id.as_bytes(), device_id.as_bytes()) && found.is_none() {
                    found = Some(c);
                }
            }
        }
        found
    }

    /// `take_slot`: reserves one of the consumer's parallel requests, or says which limit stops it.
    pub fn take_slot(&mut self, consumer_id: &str, t: f64) -> Result<(), Limit> {
        let Some(c) = self.consumer_mut(consumer_id) else {
            return Err(Limit::Parallel);
        };
        if let Some(w) = c.over_budget(t) {
            return Err(Limit::Window(w));
        }
        if c.active >= c.budget.parallel {
            return Err(Limit::Parallel);
        }
        c.active += 1;
        Ok(())
    }

    pub fn free_slot(&mut self, consumer_id: &str) {
        if let Some(c) = self.consumer_mut(consumer_id) {
            c.active = (c.active - 1).max(0);
        }
    }

    /// Adds a job to the pool (not yet routed). Returns its id.
    pub fn add_job(&mut self, job: Job) -> String {
        let id = job.id.clone();
        self.jobs.insert(id.clone(), job);
        id
    }

    /// Adds and routes a job in one step.
    pub fn submit(&mut self, job: Job, t: f64) -> Option<How> {
        let id = self.add_job(job);
        self.assign(&id, t)
    }

    /// Forgets a job that is over. Call [`Pool::release`] first.
    pub fn remove_job(&mut self, job_id: &str) -> Option<Job> {
        self.waiting.retain(|j| j != job_id);
        for d in &mut self.donors {
            d.jobs.retain(|j| j != job_id);
        }
        self.claimed.remove(job_id);
        self.jobs.remove(job_id)
    }

    /// `assign`: pick a donor for the job's session and queue it there, or in the shared queue
    /// if every eligible donor is full. Returns how it was routed, or None if no donor can take it.
    pub fn assign(&mut self, job_id: &str, t: f64) -> Option<How> {
        self.unreserve(job_id);
        let job = self.jobs.get_mut(job_id)?;
        job.donor = None;
        job.claimed = false;
        let job = self.jobs.get(job_id)?;
        let session = self.sessions.get(&job.session);
        if session.is_some_and(|s| s.provider != job.provider) {
            return None; // a session belongs to one agent; its key includes the agent
        }
        let pinned = session.and_then(|s| self.donor(&s.donor_id));
        let donors: Vec<&Donor> = self.donors.iter().filter(|d| job.may_use(d)).collect();
        let cached: HashMap<String, f64> = donors
            .iter()
            .map(|d| {
                (
                    d.id.clone(),
                    d.cached_prefix(&self.cfg, job.provider, &job.chain, t),
                )
            })
            .collect();
        let idle = session.is_some_and(|s| t - s.last_at > self.cfg.cache_ttl_seconds);
        let moved = pinned.is_some_and(|p| !job.may_use(p));
        let (donor, mut how) = route(
            &self.cfg,
            &donors,
            if moved { None } else { pinned },
            t,
            job.provider,
            job.size,
            &cached,
            idle,
        );
        if moved && how == Some(How::New) {
            how = Some(How::Switched);
        }
        let Some(donor) = donor else {
            if how == Some(How::Queued) {
                self.waiting.push_back(job_id.to_string());
            }
            return how;
        };
        if !donor.shares.contains_key(&job.provider) {
            return None;
        }
        let donor_id = donor.id.clone();
        let warm = cached.get(&donor_id).copied().unwrap_or(0.0);
        self.place(job_id, &donor_id, warm, t);
        self.donor_mut(&donor_id)?
            .jobs
            .push_back(job_id.to_string());
        how
    }

    /// `_place`: count the request against the donor now, so a burst of new sessions spreads
    /// out before any of them has finished.
    fn place(&mut self, job_id: &str, donor_id: &str, cached: f64, t: f64) {
        let Some(job) = self.jobs.get_mut(job_id) else {
            return;
        };
        let cost = request_cost(&self.cfg, job.size, cached);
        job.reserved = Some((donor_id.to_string(), cost));
        job.donor = Some(donor_id.to_string());
        job.placed_at = t;
        let (provider, key, consumer, sub) = (
            job.provider,
            job.session.clone(),
            job.consumer_id.clone(),
            job.sub,
        );
        if let Some(d) = self.donors.iter_mut().find(|d| d.id == donor_id) {
            *d.pending.entry(provider).or_insert(0.0) += cost;
        }
        let session = self.sessions.entry(key.clone()).or_insert_with(|| Session {
            key,
            consumer_id: consumer,
            donor_id: donor_id.to_string(),
            provider,
            turns: 0,
            input_tokens: 0,
            cached_tokens: 0,
            output_tokens: 0,
            last_at: 0.0,
            sub,
        });
        session.donor_id = donor_id.to_string();
        session.last_at = t;
    }

    fn unreserve(&mut self, job_id: &str) {
        let Some(job) = self.jobs.get_mut(job_id) else {
            return;
        };
        let Some((donor_id, cost)) = job.reserved.take() else {
            return;
        };
        let provider = job.provider;
        if let Some(d) = self.donors.iter_mut().find(|d| d.id == donor_id) {
            let p = d.pending.entry(provider).or_insert(0.0);
            *p = (*p - cost).max(0.0);
        }
    }

    /// `withdraw`: take an unclaimed job back. False if a donor already holds it.
    pub fn withdraw(&mut self, job_id: &str) -> bool {
        let Some(job) = self.jobs.get(job_id) else {
            return false;
        };
        if job.claimed {
            return false;
        }
        let donor = job.donor.clone();
        self.unreserve(job_id);
        if let Some(d) = donor.and_then(|id| self.donors.iter_mut().find(|d| d.id == id)) {
            if let Some(i) = d.jobs.iter().position(|j| j == job_id) {
                d.jobs.remove(i);
            }
        }
        if let Some(i) = self.waiting.iter().position(|j| j == job_id) {
            self.waiting.remove(i);
        }
        true
    }

    /// `tend`: checks on a request still waiting for its first byte, about once a second.
    /// True when it was taken back and the caller should route it again (see server.py).
    pub fn tend(&mut self, job_id: &str, t: f64) -> bool {
        let Some(job) = self.jobs.get(job_id) else {
            return false;
        };
        if job.started {
            return false;
        }
        let donor = job.donor.as_deref().and_then(|id| self.donor(id));
        if job.claimed {
            let Some(donor) = donor else { return false };
            if donor.available(job.provider, t) && t - job.claimed_at < CLAIM_SECONDS {
                return false;
            }
            let id = donor.id.clone();
            self.release(job_id);
            if let Some(job) = self.jobs.get_mut(job_id) {
                job.avoid = Some(id);
            }
            return true;
        }
        let Some(donor) = donor else {
            let cfg = &self.cfg;
            let hope =
                self.donors.iter().filter(|d| job.may_use(d)).any(|d| {
                    d.eligible(cfg, job.provider, t) || d.eligible_soon(cfg, job.provider, t)
                });
            return !hope && self.withdraw(job_id);
        };
        if !donor.eligible(&self.cfg, job.provider, t) {
            return self.withdraw(job_id);
        }
        if t - job.placed_at > self.cfg.pin_wait_seconds
            && self.donors.iter().any(|d| {
                d.id != donor.id
                    && job.may_use(d)
                    && d.free_slots() > 0
                    && d.eligible(&self.cfg, job.provider, t)
            })
        {
            let id = donor.id.clone();
            if let Some(job) = self.jobs.get_mut(job_id) {
                job.avoid = Some(id);
            }
            return self.withdraw(job_id);
        }
        false
    }

    /// `_next_for`: the oldest request this donor may take, from its own queue or the shared
    /// one. A shared one is placed on the donor; either is taken off its queue.
    pub fn next_for(&mut self, donor_id: &str, t: f64) -> Option<String> {
        self.next_transport(donor_id, t, false)
    }

    /// A socket can never claim a gateway-direct attempt, even for the same donor id.
    pub fn next_transport(&mut self, donor_id: &str, t: f64, hosted: bool) -> Option<String> {
        let di = self.donors.iter().position(|d| d.id == donor_id)?;
        if self.donors[di].paused_by().is_some()
            || (self.donors[di].jobs.is_empty() && self.waiting.is_empty())
        {
            return None;
        }
        let jobs = &self.jobs;
        self.donors[di]
            .jobs
            .retain(|j| jobs.get(j).is_some_and(|j| !j.cancelled));
        let donor = &self.donors[di];
        let ok: HashMap<Provider, bool> = donor
            .shares
            .keys()
            .map(|p| {
                (
                    *p,
                    donor.hosted.contains_key(p) == hosted && donor.eligible(&self.cfg, *p, t),
                )
            })
            .collect();
        let ok = |p: Provider| ok.get(&p).copied().unwrap_or(false);
        let own = donor.jobs.iter().find(|id| {
            let j = &self.jobs[*id];
            ok(j.provider)
                && donor.fits(
                    j.provider,
                    j.reserved.as_ref().map_or(MIN_REQUEST_TOKENS, |r| r.1),
                    t,
                )
        });
        let shared = self.waiting.iter().find(|id| {
            let Some(j) = self.jobs.get(*id) else {
                return false;
            };
            ok(j.provider)
                && !j.cancelled
                && j.may_use(donor)
                && donor.fits(
                    j.provider,
                    request_cost(
                        &self.cfg,
                        j.size,
                        donor.cached_prefix(&self.cfg, j.provider, &j.chain, t),
                    ),
                    t,
                )
        });
        let (own, shared) = (own.cloned(), shared.cloned());
        if let Some(s) = shared {
            let older = own
                .as_ref()
                .is_none_or(|o| self.jobs[&s].arrived < self.jobs[o].arrived);
            if older {
                self.waiting.retain(|j| *j != s);
                let j = &self.jobs[&s];
                let cached = self.donors[di].cached_prefix(&self.cfg, j.provider, &j.chain, t);
                self.place(&s, donor_id, cached, t);
                return Some(s);
            }
        }
        if let Some(o) = &own {
            let d = &mut self.donors[di];
            if let Some(i) = d.jobs.iter().position(|j| j == o) {
                d.jobs.remove(i);
            }
        }
        own
    }

    /// A donor checks in (a v1 poll, a v2 status or heartbeat).
    pub fn seen(&mut self, donor_id: &str, t: f64) {
        if let Some(d) = self.donor_mut(donor_id) {
            d.last_seen = t;
        }
    }

    /// `poll` without the wait: the donor checks in and claims the next request it may take,
    /// if any. The gateway waits (v1 long poll) or pushes `job` frames (v2) around this.
    pub fn poll(&mut self, donor_id: &str, t: f64) -> Option<String> {
        self.seen(donor_id, t);
        let job_id = self.next_for(donor_id, t)?;
        self.claim(donor_id, &job_id, t);
        Some(job_id)
    }

    /// Claims a job for a donor (the second half of [`Pool::poll`]), without counting the
    /// call as a sign of life: a long poll that waits on calls this when work arrives.
    pub fn claim(&mut self, donor_id: &str, job_id: &str, t: f64) {
        let Some(job) = self.jobs.get_mut(job_id) else {
            return;
        };
        job.claimed = true;
        job.claimed_at = t;
        job.held = job.reserved.as_ref().map_or(MIN_REQUEST_TOKENS, |r| r.1);
        let (provider, held) = (job.provider, job.held);
        if let Some(d) = self.donors.iter_mut().find(|d| d.id == donor_id) {
            d.note_claimed(&self.cfg, provider, t);
            *d.inflight.entry(provider).or_insert(0.0) += held;
            d.active_jobs += 1;
        }
        self.claimed.insert(job_id.to_string());
    }

    /// `others`: could another donor than the job's take it?
    pub fn others(&self, job_id: &str, t: f64) -> bool {
        let Some(job) = self.jobs.get(job_id) else {
            return false;
        };
        self.donors.iter().any(|d| {
            job.donor.as_deref() != Some(d.id.as_str())
                && job.may_use(d)
                && d.eligible(&self.cfg, job.provider, t)
        })
    }

    /// `start`: the donor's first answer, the provider's status. False if the job was taken back.
    pub fn start(&mut self, donor_id: &str, job_id: &str, status: u16, meta: Meta) -> bool {
        if !self.claimed.contains(job_id) {
            return false;
        }
        let Some(job) = self.jobs.get_mut(job_id) else {
            return false;
        };
        if job.donor.as_deref() != Some(donor_id) || job.started {
            return false;
        }
        job.status = status;
        job.meta = meta;
        job.started = true;
        true
    }

    pub fn mark_fault(&mut self, donor_id: &str, provider: Provider, state: FaultState, t: f64) {
        if let Some(d) = self.donor_mut(donor_id) {
            d.note_fault(provider, state, t);
        }
    }

    /// `bench` (and `mark_limited`): benches a provider on a donor until the limit it hit
    /// lifts, and returns that time. The full window decides: a 5-hour limit lifts at the
    /// 5-hour reset, not the weekly one. The donor's own stop-at counts as a full week. With no
    /// full window, the provider's retry-after decides, and without that a short wait that
    /// doubles with each limit in a row (60 s up to an hour).
    pub fn bench(
        &mut self,
        donor_id: &str,
        provider: Provider,
        meta: &Meta,
        t: f64,
    ) -> Option<f64> {
        let donor = self.donor_mut(donor_id)?;
        Some(bench(donor, provider, meta, t))
    }

    /// The admin resumes a donor: unpaused, and every bench and strike forgotten.
    pub fn resume_donor(&mut self, donor_id: &str) -> bool {
        let Some(d) = self.donor_mut(donor_id) else {
            return false;
        };
        d.paused = false;
        d.limited_until.clear();
        d.limit_strikes.clear();
        true
    }

    /// `finish`: a request completed with `(input, cached, output)` tokens.
    pub fn finish(&mut self, job_id: &str, usage: (i64, i64, i64), t: f64) {
        let (inp, cached, out) = usage;
        let Some(job) = self.jobs.get(job_id) else {
            return;
        };
        let Some(donor_id) = job.donor.clone() else {
            return;
        };
        let (provider, chain, claimed_at, consumer_id, session) = (
            job.provider,
            job.chain.clone(),
            job.claimed_at,
            job.consumer_id.clone(),
            job.session.clone(),
        );
        let weighted = (inp - cached) as f64 + cached as f64 * CACHE_WEIGHT + out as f64;
        let cfg = self.cfg.clone();
        if let Some(d) = self.donor_mut(&donor_id) {
            d.used_tokens += inp + out;
            *d.tokens.entry(provider).or_insert(0) += inp + out;
            d.requests += 1;
            d.limit_strikes.remove(&provider);
            d.note_load(provider, weighted, t);
            d.note_prefix(&cfg, provider, &chain, t);
            d.note_sent(provider, weighted, claimed_at, t);
        }
        if let Some(c) = self.consumer_mut(&consumer_id) {
            c.requests += 1;
            c.last_seen = Some(t);
            c.note_usage(t, weighted);
        }
        if let Some(s) = self.sessions.get_mut(&session) {
            s.turns += 1;
            s.input_tokens += inp;
            s.cached_tokens += cached;
            s.output_tokens += out;
            s.last_at = t;
        }
    }

    /// `failed`: the consumer was seen, though its request failed.
    pub fn failed(&mut self, job_id: &str, t: f64) {
        let Some(consumer_id) = self.jobs.get(job_id).map(|j| j.consumer_id.clone()) else {
            return;
        };
        if let Some(c) = self.consumer_mut(&consumer_id) {
            c.last_seen = Some(t);
        }
    }

    /// `release`: the request is over on its donor, or taken back from it: free what it held.
    pub fn release(&mut self, job_id: &str) {
        self.unreserve(job_id);
        if self.claimed.remove(job_id) {
            let Some(job) = self.jobs.get(job_id) else {
                return;
            };
            let (provider, held, donor) = (job.provider, job.held, job.donor.clone());
            if let Some(d) = donor.and_then(|id| self.donors.iter_mut().find(|d| d.id == id)) {
                d.active_jobs = (d.active_jobs - 1).max(0);
                let left = d.inflight.get(&provider).copied().unwrap_or(0.0) - held;
                d.inflight
                    .insert(provider, if left >= 1.0 { left } else { 0.0 }); // no float dust
            }
        } else {
            self.withdraw(job_id);
        }
        if let Some(job) = self.jobs.get_mut(job_id) {
            job.held = 0.0;
            job.claimed = false;
        }
    }

    /// `claimed_by`: the job, if this donor holds it.
    pub fn claimed_by(&self, donor_id: &str, job_id: &str) -> Option<&Job> {
        if !self.claimed.contains(job_id) {
            return None;
        }
        self.jobs
            .get(job_id)
            .filter(|j| j.donor.as_deref() == Some(donor_id))
    }

    /// The parts of `/api/state` the pool knows (see docs/API.md); the gateway adds the rest.
    pub fn snapshot(&self, t: f64) -> serde_json::Value {
        let mut sessions: Vec<&Session> = self.sessions.values().collect();
        sessions.sort_by(|a, b| b.last_at.total_cmp(&a.last_at));
        serde_json::json!({
            "gateway": {"policy": self.cfg.policy_view()},
            "donors": self.donors.iter().map(|d| d.public(&self.cfg, t)).collect::<Vec<_>>(),
            "consumers": self.consumers.iter().map(|c| c.public(t)).collect::<Vec<_>>(),
            "sessions": sessions.iter().take(50).map(|s| s.public()).collect::<Vec<_>>(),
            "queued": self.waiting.len(),
        })
    }
}

/// Accept only positive, finite delays no longer than a week, including from older donors.
pub fn retry_after_seconds(meta: &Meta) -> Option<f64> {
    meta.get("retry-after")
        .and_then(|r| provider::py_float(r))
        .filter(|&r| r > 0.0 && r <= MAX_RETRY_AFTER_SECONDS)
}

/// `Relay.bench` on one donor. See [`Pool::bench`].
pub fn bench(donor: &mut Donor, provider: Provider, meta: &Meta, t: f64) -> f64 {
    let quota = quota_from_meta(provider, meta).unwrap_or_default();
    let mut resets: Vec<f64> = Window::ALL
        .iter()
        .filter(|w| quota.pct(**w).unwrap_or(0.0) >= FULL_PCT)
        .map(|w| quota.reset_at(*w).unwrap_or(0.0))
        .collect();
    if meta.get("relay-reason").map(String::as_str) == Some("donor_limit") {
        resets.push(
            donor
                .current(provider, Window::Week, t)
                .and_then(|w| w.reset_at)
                .unwrap_or(0.0),
        );
    }
    let mut until = resets.into_iter().filter(|r| *r > t).fold(0.0, f64::max);
    if until == 0.0 {
        if let Some(retry) = retry_after_seconds(meta) {
            until = t + retry;
        }
    }
    let strikes = donor.limit_strikes.get(&provider).copied().unwrap_or(0);
    if until == 0.0 {
        let wait = LIMIT_BACKOFF_SECONDS * 2f64.powi(strikes.min(62) as i32);
        until = t + EXHAUSTED_FALLBACK_SECONDS.min(wait);
    }
    donor
        .limit_strikes
        .insert(provider, strikes.saturating_add(1));
    donor.limited_until.insert(provider, until);
    if provider == Provider::Codex {
        donor.codex_benched_at = Some(t);
    }
    until
}
