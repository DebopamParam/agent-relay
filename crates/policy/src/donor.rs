//! `Donor` from server.py: shares, usage windows, the token-per-percent estimate, headroom,
//! the account ceiling, faults, owner settings and state. Every method takes the time.

use crate::config::Config;
use crate::consts::*;
use crate::request::Mark;
use provider::{py_round, CodexUsageReading, Provider, Quota, Window, CODEX_USAGE_FRESH_SECONDS};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

/// One usage window of one provider on one donor, as the relay last saw it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowState {
    /// Account usage when the relay first used this window.
    pub base: f64,
    /// Routing high-water mark within the current window.
    pub pct: f64,
    /// Latest reading when it was lower than the high-water mark.
    pub reported_pct: Option<f64>,
    pub reset_at: Option<f64>,
    /// When the latest reading came. None for a window from an older state file.
    pub read_at: Option<f64>,
    /// The last reading was from the Codex usage endpoint.
    pub endpoint: bool,
    /// When the window's first reading came; requests started later are measured against it.
    pub since: Option<f64>,
    /// Tokens of requests that were running at the first reading.
    pub pre: f64,
    /// (finished at, weighted tokens) of requests not surely in the latest reading.
    pub recent: Vec<(f64, f64)>,
    /// Best learned tokens-per-point bound.
    pub floor: f64,
    /// Some bound spans STRONG_POINTS points.
    pub strong: bool,
}

impl WindowState {
    /// A window as an older state file (or a test) holds it: base, pct and reset only.
    pub fn plain(base: f64, pct: f64, reset_at: Option<f64>) -> WindowState {
        WindowState {
            base,
            pct,
            reset_at,
            ..WindowState::default()
        }
    }

    fn fresh_codex_reading(&self, t: f64) -> bool {
        self.read_at
            .is_some_and(|at| t - at <= CODEX_USAGE_FRESH_SECONDS)
    }
}

/// Readings and finished requests of one window, for the rate bound. In memory only.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    pub since: Option<f64>,
    /// (time, percent): the first reading at each percent, last 8.
    pub bases: Vec<(f64, f64)>,
    /// (started, finished, weighted tokens), last 64.
    pub done: Vec<(f64, f64, f64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultState {
    LoginRejected,
    Unreachable,
}

impl FaultState {
    pub fn as_str(self) -> &'static str {
        match self {
            FaultState::LoginRejected => "login_rejected",
            FaultState::Unreachable => "unreachable",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fault {
    pub state: FaultState,
    pub until: f64,
    /// The donor left the login out of its report since the fault.
    pub dropped: bool,
}

/// The device owner's own settings. The admin's share caps each window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Owner {
    pub paused: Vec<Provider>,
    pub shares: BTreeMap<Provider, BTreeMap<Window, f64>>,
}

impl Owner {
    /// The owner's choice or the default, capped by the admin's share.
    pub fn effective_share(&self, provider: Provider, window: Window, admin: f64) -> f64 {
        let requested = self
            .shares
            .get(&provider)
            .and_then(|s| s.get(&window))
            .copied()
            .unwrap_or(DEFAULT_OWNER_SHARE);
        admin.min(requested)
    }

    pub fn to_json(&self) -> serde_json::Value {
        let mut paused: Vec<&str> = self.paused.iter().map(|p| p.as_str()).collect();
        paused.sort_unstable();
        let shares: serde_json::Map<String, serde_json::Value> = self
            .shares
            .iter()
            .map(|(p, ws)| {
                let ws: serde_json::Map<String, serde_json::Value> = ws
                    .iter()
                    .map(|(w, v)| (w.as_str().to_string(), serde_json::json!(v)))
                    .collect();
                (p.as_str().to_string(), serde_json::Value::Object(ws))
            })
            .collect();
        serde_json::json!({"paused": paused, "shares": shares})
    }
}

fn owner_from_value(data: &serde_json::Map<String, serde_json::Value>) -> Owner {
    let mut owner = Owner::default();
    if let Some(serde_json::Value::Object(shares)) = data.get("shares") {
        for (p, windows) in shares {
            let (Some(provider), serde_json::Value::Object(windows)) =
                (Provider::parse(p), windows)
            else {
                continue;
            };
            let got: BTreeMap<Window, f64> = windows
                .iter()
                .filter_map(|(w, v)| {
                    let w = Window::parse(w)?;
                    let v = v.as_f64().filter(|_| v.is_number())?;
                    (0.0..=100.0).contains(&v).then_some((w, v))
                })
                .collect();
            if !got.is_empty() {
                owner.shares.insert(provider, got);
            }
        }
    }
    if let Some(serde_json::Value::Array(paused)) = data.get("paused") {
        let mut ps: Vec<Provider> = paused
            .iter()
            .filter_map(|p| p.as_str().and_then(Provider::parse))
            .collect();
        ps.sort_by_key(|p| p.as_str());
        ps.dedup();
        owner.paused = ps;
    }
    owner
}

/// The owner's settings from `X-Donor-Owner` (or v2 `status.owner`), or None if malformed.
/// Unknown agents, windows and values outside 0..100 are dropped. Nothing here can raise
/// what the admin set.
///
/// Python's parser also takes `NaN` and `1e400`, which then fail the 0..100 check; this one
/// refuses the whole header for them, so the previous settings stay.
pub fn parse_owner(raw: &str) -> Option<Owner> {
    if raw.len() > 2048 {
        return None;
    }
    let data: serde_json::Value = serde_json::from_str(raw).ok()?;
    let obj = data.as_object()?;
    if obj.get("paused").is_some_and(|v| !v.is_array())
        || obj.get("shares").is_some_and(|v| !v.is_object())
    {
        return None;
    }
    Some(owner_from_value(obj))
}

/// `clean_owner` in donor.py: the owner's settings with anything unknown dropped. Never fails.
pub fn clean_owner(data: &serde_json::Value) -> Owner {
    match data.as_object() {
        Some(obj) => owner_from_value(obj),
        None => Owner::default(),
    }
}

/// A provider's state on one donor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderState {
    Off,
    Paused,
    Duplicate,
    LoginRejected,
    Unreachable,
    NoLogin,
    Exhausted,
    Ceiling,
    Ok,
}

impl ProviderState {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderState::Off => "off",
            ProviderState::Paused => "paused",
            ProviderState::Duplicate => "duplicate",
            ProviderState::LoginRejected => "login_rejected",
            ProviderState::Unreachable => "unreachable",
            ProviderState::NoLogin => "no_login",
            ProviderState::Exhausted => "exhausted",
            ProviderState::Ceiling => "ceiling",
            ProviderState::Ok => "ok",
        }
    }
}

/// A donor's state as the dashboard shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DonorState {
    Ready,
    Busy,
    Exhausted,
    Ceiling,
    Paused,
    Offline,
    LoginRejected,
    Unreachable,
    NoLogin,
}

impl DonorState {
    pub fn as_str(self) -> &'static str {
        match self {
            DonorState::Ready => "ready",
            DonorState::Busy => "busy",
            DonorState::Exhausted => "exhausted",
            DonorState::Ceiling => "ceiling",
            DonorState::Paused => "paused",
            DonorState::Offline => "offline",
            DonorState::LoginRejected => "login_rejected",
            DonorState::Unreachable => "unreachable",
            DonorState::NoLogin => "no_login",
        }
    }
}

/// One donor device, with everything the relay knows and guesses about it.
#[derive(Clone, Debug)]
pub struct Donor {
    /// Gateway-owned availability, independent of the sharing socket. The first
    /// deadline covers the lease, the second mandatory quota freshness.
    pub hosted: BTreeMap<Provider, (f64, f64, f64)>,
    pub id: String,
    /// The device's original donor id for an additional login.
    pub account_of: Option<String>,
    pub name: String,
    pub token_sha: String,
    pub created_at: f64,
    /// Per provider, the percent of each window the relay may use.
    pub shares: BTreeMap<Provider, BTreeMap<Window, f64>>,
    pub used_tokens: i64,
    pub requests: i64,
    pub paused: bool,
    /// provider -> time the provider said to wait until.
    pub limited_until: BTreeMap<Provider, f64>,
    /// When the Codex cooldown was assigned, so an older poll cannot clear it.
    pub codex_benched_at: Option<f64>,
    pub codex_usage: Option<CodexUsageReading>,
    /// The connected app can check usage without sending model requests.
    pub codex_polling: bool,
    antigravity_sample: Option<(f64, bool)>,
    /// provider -> limits in a row without a full window. In memory only.
    pub limit_strikes: BTreeMap<Provider, u32>,
    pub windows: BTreeMap<Provider, BTreeMap<Window, WindowState>>,
    /// provider -> tokens relayed.
    pub tokens: BTreeMap<Provider, i64>,
    /// Providers signed in on the device, as it last reported. None: never reported.
    pub logins: Option<Vec<Provider>>,
    pub last_seen: f64,
    pub quota: BTreeMap<Provider, Quota>,
    pub active_jobs: i64,
    /// Requests queued on this donor, oldest first (job ids).
    pub jobs: VecDeque<String>,
    pub slots: i64,
    /// Sends heartbeats (or v2 status), so it is alive while every slot is busy.
    pub beats: bool,
    /// provider -> expected tokens of requests it holds.
    pub inflight: BTreeMap<Provider, f64>,
    pub faults: BTreeMap<Provider, Fault>,
    pub samples: BTreeMap<(Provider, Window), Sample>,
    /// provider -> (tokens served, fading, as of time).
    pub recent: BTreeMap<Provider, (f64, f64)>,
    /// provider -> tokens expected from requests now placed here.
    pub pending: BTreeMap<Provider, f64>,
    /// provider -> {prompt prefix mark: time this login last sent it}.
    pub warm: BTreeMap<Provider, HashMap<Mark, f64>>,
    pub owner: Owner,
    /// provider -> (no try before this time, wait after the next try) for a login kept out by
    /// readings that may be old. In memory only.
    pub probe: BTreeMap<Provider, (f64, f64)>,
    /// When this donor started actively sharing each provider (in memory only, for duplicate
    /// account arbitration: the earliest active donor wins).
    pub sharing_since: BTreeMap<Provider, f64>,
    /// Providers turned off because another donor started sharing the same account earlier.
    /// In memory only.
    pub duplicate: BTreeSet<Provider>,
}

fn get0(m: &BTreeMap<Provider, f64>, p: Provider) -> f64 {
    m.get(&p).copied().unwrap_or(0.0)
}

/// Python's `bool(x)` for an optional number: None and 0 are false.
fn truthy(x: Option<f64>) -> Option<f64> {
    x.filter(|v| *v != 0.0)
}

impl Donor {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        token_sha: impl Into<String>,
        created_at: f64,
        shares: BTreeMap<Provider, BTreeMap<Window, f64>>,
    ) -> Donor {
        Donor {
            hosted: BTreeMap::new(),
            id: id.into(),
            account_of: None,
            name: name.into(),
            token_sha: token_sha.into(),
            created_at,
            shares,
            used_tokens: 0,
            requests: 0,
            paused: false,
            limited_until: BTreeMap::new(),
            codex_benched_at: None,
            codex_usage: None,
            codex_polling: false,
            antigravity_sample: None,
            limit_strikes: BTreeMap::new(),
            windows: BTreeMap::new(),
            tokens: BTreeMap::new(),
            logins: None,
            last_seen: 0.0,
            quota: BTreeMap::new(),
            active_jobs: 0,
            jobs: VecDeque::new(),
            slots: DEFAULT_SLOTS,
            beats: false,
            inflight: BTreeMap::new(),
            faults: BTreeMap::new(),
            samples: BTreeMap::new(),
            recent: BTreeMap::new(),
            pending: BTreeMap::new(),
            warm: BTreeMap::new(),
            owner: Owner::default(),
            probe: BTreeMap::new(),
            sharing_since: BTreeMap::new(),
            duplicate: BTreeSet::new(),
        }
    }

    /// Tokens this donor served lately, fading over time, plus what its placed requests should cost.
    pub fn load(&self, provider: Provider, t: f64) -> f64 {
        let (value, at) = self.recent.get(&provider).copied().unwrap_or((0.0, t));
        value * 0.5f64.powf((t - at).max(0.0) / LOAD_HALF_LIFE_SECONDS)
            + get0(&self.pending, provider)
    }

    pub fn note_load(&mut self, provider: Provider, tokens: f64, t: f64) {
        let v = self.load(provider, t) - get0(&self.pending, provider) + tokens;
        self.recent.insert(provider, (v, t));
    }

    /// Tokens at the start of a prompt that this donor's login sent recently, so the provider
    /// has them cached.
    pub fn cached_prefix(
        &self,
        cfg: &Config,
        provider: Provider,
        chain: &[(Mark, f64)],
        t: f64,
    ) -> f64 {
        if let Some(seen) = self.warm.get(&provider).filter(|s| !s.is_empty()) {
            for (mark, tokens) in chain.iter().rev() {
                let at = seen.get(mark).copied().unwrap_or(-cfg.cache_ttl_seconds);
                if t - at < cfg.cache_ttl_seconds {
                    return *tokens;
                }
            }
        }
        0.0
    }

    pub fn note_prefix(&mut self, cfg: &Config, provider: Provider, chain: &[(Mark, f64)], t: f64) {
        let seen = self.warm.entry(provider).or_default();
        let last = chain.len().saturating_sub(1);
        for (i, (mark, _)) in chain.iter().enumerate() {
            // enough marks to find a shared start, without one per message
            if i < 32 || i % 8 == 0 || i == last {
                seen.insert(*mark, t);
            }
        }
        if seen.len() > 20000 {
            seen.retain(|_, at| t - *at < cfg.cache_ttl_seconds);
        }
    }

    /// The share in effect, with the admin's share as the hard cap.
    pub fn share(&self, provider: Provider, window: Window) -> f64 {
        let admin = self
            .shares
            .get(&provider)
            .and_then(|s| s.get(&window))
            .copied()
            .unwrap_or(0.0);
        self.owner.effective_share(provider, window, admin)
    }

    pub fn owner_paused(&self, provider: Provider) -> bool {
        self.owner.paused.contains(&provider)
    }

    pub fn current(&self, provider: Provider, window: Window, t: f64) -> Option<&WindowState> {
        let w = self.windows.get(&provider)?.get(&window)?;
        if self.omitted_by_endpoint(provider, window, Some(w)) {
            return None;
        }
        match truthy(w.reset_at) {
            Some(reset) if t >= reset => None,
            _ => Some(w),
        }
    }

    fn omitted_by_endpoint(
        &self,
        provider: Provider,
        window: Window,
        old: Option<&WindowState>,
    ) -> bool {
        provider == Provider::Codex
            && self.codex_usage.is_some_and(|reading| {
                reading.quota.pct(window).is_none()
                    && old
                        .and_then(|w| w.read_at)
                        .is_none_or(|at| at <= reading.read_at)
            })
    }

    fn active_endpoint_limit(&self, t: f64) -> bool {
        self.codex_usage.is_some_and(|r| {
            let full = |w| r.quota.pct(w).is_some_and(|pct| pct >= FULL_PCT);
            let any_full = Window::ALL.into_iter().any(full);
            r.limit_reached
                && t - r.read_at <= CODEX_USAGE_FRESH_SECONDS
                && Window::ALL
                    .into_iter()
                    .any(|w| (!any_full || full(w)) && r.quota.reset_at(w).is_some_and(|at| at > t))
        })
    }

    fn current_mut(
        &mut self,
        provider: Provider,
        window: Window,
        t: f64,
    ) -> Option<&mut WindowState> {
        let w = self.windows.get_mut(&provider)?.get_mut(&window)?;
        match truthy(w.reset_at) {
            Some(reset) if t >= reset => None,
            _ => Some(w),
        }
    }

    /// Points of this window's limit used since the relay started using it, as last reported.
    /// The provider reports usage for the whole account, so the owner's own use counts too.
    pub fn donated(&self, provider: Provider, window: Window, t: f64) -> f64 {
        self.current(provider, window, t)
            .map_or(0.0, |w| (w.pct - w.base).max(0.0))
    }

    /// A low estimate of how many weighted tokens move this window by one percent point.
    /// See server.py for the reasoning; the numbers are the same.
    pub fn tokens_per_pct(&self, provider: Provider, window: Window, t: f64) -> f64 {
        match self.current(provider, window, t) {
            Some(w) if w.strong => w.floor.max(1.0),
            Some(w) => w.floor.max(COLD_TOKENS_PER_PCT),
            None => COLD_TOKENS_PER_PCT,
        }
    }

    /// (points used since the relay started, account percent) this window will show once what
    /// the relay already sent is reported. The percent is None while nothing is reported.
    /// `settled` asks for the reported numbers alone.
    pub fn predicted(
        &self,
        provider: Provider,
        window: Window,
        t: f64,
        settled: bool,
    ) -> (f64, Option<f64>) {
        let w = self.current(provider, window, t);
        let mut busy = get0(&self.inflight, provider);
        let mut unreported = w.map_or(0.0, |w| {
            w.pre + w.recent.iter().fold(0.0, |a, (_, n)| a + n)
        });
        let lapsed = w.is_some_and(|w| t - w.read_at.unwrap_or(t) > GUESS_SECONDS);
        if settled || (busy <= 0.0 && lapsed) {
            busy = 0.0;
            unreported = 0.0;
        }
        let mut extra = 0.0;
        if busy + unreported > 0.0 {
            extra = (unreported + busy) / self.tokens_per_pct(provider, window, t);
        }
        match w {
            None => (extra, None),
            Some(w) => ((w.pct - w.base).max(0.0) + extra, Some(w.pct + extra)),
        }
    }

    pub fn headroom(&self, provider: Provider, t: f64, settled: bool) -> f64 {
        Window::ALL
            .iter()
            .map(|w| self.share(provider, *w) - self.routing_prediction(provider, *w, t, settled).0)
            .fold(f64::INFINITY, f64::min)
    }

    fn routing_prediction(
        &self,
        provider: Provider,
        window: Window,
        t: f64,
        settled: bool,
    ) -> (f64, Option<f64>) {
        if provider == Provider::Codex
            && self.codex_polling
            && self
                .current(provider, window, t)
                .is_some_and(|w| !w.fresh_codex_reading(t))
        {
            let busy = if settled {
                0.0
            } else {
                get0(&self.inflight, provider)
            };
            return (busy / self.tokens_per_pct(provider, window, t), None);
        }
        self.predicted(provider, window, t, settled)
    }

    /// Whether a request of this expected cost still fits the share next to what the donor
    /// runs. A donor that runs nothing for the provider may always take one.
    pub fn fits(&self, provider: Provider, cost: f64, t: f64) -> bool {
        if get0(&self.inflight, provider) <= 0.0 {
            return true;
        }
        Window::ALL.iter().all(|w| {
            self.share(provider, *w)
                - self.routing_prediction(provider, *w, t, false).0
                - cost / self.tokens_per_pct(provider, *w, t)
                >= 0.0
        })
    }

    pub fn over_ceiling(&self, cfg: &Config, provider: Provider, t: f64, settled: bool) -> bool {
        Window::ALL.iter().any(|w| {
            self.routing_prediction(provider, *w, t, settled)
                .1
                .is_some_and(|pct| pct >= cfg.account_ceiling)
        })
    }

    /// A usage reading from the provider's response headers.
    pub fn note_quota(&mut self, provider: Provider, quota: &Quota, t: f64) {
        self.note_reading(provider, quota, t, false);
    }

    pub fn note_codex_usage(&mut self, reading: CodexUsageReading) -> bool {
        if self
            .codex_usage
            .is_some_and(|r| r.read_at >= reading.read_at)
        {
            return false;
        }
        self.note_reading(Provider::Codex, &reading.quota, reading.read_at, true);
        self.codex_usage = Some(reading);
        if !reading.limit_reached && self.codex_benched_at.is_none_or(|t| t < reading.read_at) {
            self.limited_until.remove(&Provider::Codex);
            self.limit_strikes.remove(&Provider::Codex);
        }
        true
    }

    pub fn note_antigravity_usage(
        &mut self,
        reading: &provider::antigravity::AntigravityShareReading,
        now: f64,
    ) -> bool {
        if !(now - provider::antigravity::FRESH_SECONDS..=now + 30.0).contains(&reading.read_at)
            || self
                .antigravity_sample
                .is_some_and(|(at, _)| at >= reading.read_at)
        {
            return false;
        }
        let quota = reading.gemini;
        self.antigravity_sample = Some((reading.read_at, quota.is_some()));
        if let Some(quota) = quota {
            self.note_reading(Provider::Antigravity, &quota, reading.read_at, true);
        }
        true
    }

    fn note_reading(&mut self, provider: Provider, quota: &Quota, t: f64, endpoint: bool) {
        let exact = provider == Provider::Antigravity
            || (provider == Provider::Codex && (endpoint || self.codex_polling));
        self.windows.entry(provider).or_default();
        for window in Window::ALL {
            let Some(pct) = quota.pct(window) else {
                continue;
            };
            let reset = quota.reset_at(window);
            if self.windows[&provider]
                .get(&window)
                .and_then(|w| w.read_at)
                .is_some_and(|at| at > t || (endpoint && at == t))
                || (provider == Provider::Codex && self.codex_usage.is_some_and(|r| r.read_at >= t))
            {
                continue;
            }
            let fresh = match self.current(provider, window, t) {
                None => true,
                Some(w) => {
                    (provider == Provider::Antigravity
                        && w.reset_at.is_some()
                        && reset.is_none()
                        && pct == 0.0)
                        || (!endpoint && pct < w.pct - 1.0)
                        || (endpoint
                            && reset
                                .zip(w.reset_at)
                                .is_some_and(|(new, old)| (new - old).abs() > 60.0))
                }
            };
            if fresh {
                self.probe.remove(&provider);
                let w = WindowState {
                    base: pct,
                    pct,
                    reset_at: reset,
                    read_at: Some(t),
                    endpoint,
                    since: Some(t),
                    ..WindowState::default()
                };
                bound(&mut self.samples, provider, window, &w, t);
                self.windows.entry(provider).or_default().insert(window, w);
                continue;
            }
            let Some(w) = self.current_mut(provider, window, t) else {
                continue;
            };
            w.since.get_or_insert(t);
            if t - w.read_at.unwrap_or(t) > GUESS_SECONDS {
                w.pre = 0.0; // the guess lapsed and the donor went by the reported numbers
            }
            // Finished well before this reading: in it, or worth less than a point.
            w.recent.retain(|(end, _)| *end > t - METER_LAG_SECONDS);
            w.read_at = Some(t);
            w.endpoint = endpoint;
            if exact {
                w.pct = pct;
                w.base = w.base.min(pct);
                w.reported_pct = None;
            } else {
                w.reported_pct = (pct < w.pct).then_some(pct);
                w.pct = w.pct.max(pct);
            }
            w.reset_at = truthy(reset).or(w.reset_at);
            let snapshot = w.clone();
            let (b, strong) = bound(&mut self.samples, provider, window, &snapshot, t);
            if let Some(w) = self.current_mut(provider, window, t) {
                if b > w.floor {
                    w.floor = b;
                }
                w.strong = w.strong || strong;
            }
        }
    }

    /// A finished request's weighted tokens, for tokens_per_pct() and predicted().
    pub fn note_sent(&mut self, provider: Provider, weighted: f64, started_at: f64, t: f64) {
        for window in Window::ALL {
            let Some(w) = self.current_mut(provider, window, t) else {
                continue;
            };
            let Some(since) = w.since else {
                continue; // a window from an older state file: wait for its next reading
            };
            if started_at < since {
                // Running when the window's first reading came: it may be in the base, so it
                // counts on top of the reported points (conservative).
                w.pre += weighted;
            } else {
                w.recent.push((t, weighted));
                let n = w.recent.len();
                if n > 256 {
                    w.recent.drain(..n - 256);
                }
                if let Some(sample) = self.samples.get_mut(&(provider, window)) {
                    if sample.since == Some(since) {
                        sample.done.push((started_at, t, weighted));
                        let n = sample.done.len();
                        if n > 64 {
                            sample.done.drain(..n - 64);
                        }
                    }
                }
            }
        }
    }

    /// The logins the donor device reports. True if anything changed. A rejected login is
    /// cleared when the donor lists it again after having left it out.
    pub fn note_logins(&mut self, found: Vec<Provider>, _t: f64) -> bool {
        let mut changed = self.logins.as_ref() != Some(&found);
        for (provider, fault) in self.faults.iter_mut() {
            if fault.state != FaultState::LoginRejected {
                continue;
            }
            if !found.contains(provider) {
                fault.dropped = true;
            }
        }
        let before = self.faults.len();
        self.faults.retain(|p, f| {
            !(f.state == FaultState::LoginRejected && found.contains(p) && f.dropped)
        });
        changed |= self.faults.len() != before;
        self.logins = Some(found);
        changed
    }

    pub fn note_fault(&mut self, provider: Provider, state: FaultState, t: f64) {
        let seconds = match state {
            FaultState::LoginRejected => LOGIN_RETRY_SECONDS,
            FaultState::Unreachable => UNREACHABLE_SECONDS,
        };
        let dropped = self.logins.as_ref().is_some_and(|l| !l.contains(&provider));
        self.faults.insert(
            provider,
            Fault {
                state,
                until: t + seconds,
                dropped,
            },
        );
    }

    pub fn alive(&self, t: f64) -> bool {
        t - self.last_seen
            <= if self.beats {
                HEARTBEAT_STALE_SECONDS
            } else {
                DONOR_STALE_SECONDS
            }
    }

    pub fn available(&self, provider: Provider, t: f64) -> bool {
        self.hosted
            .get(&provider)
            .map_or_else(|| self.alive(t), |(until, _, _)| t < *until)
    }

    pub fn free_slots(&self) -> i64 {
        self.slots - self.active_jobs - self.jobs.len() as i64
    }

    /// Whether this donor is healthy enough to serve `provider` right now (no active fault,
    /// and for Antigravity, a fresh available quota/model reading). Used by duplicate
    /// arbitration so an unreachable/broken donor never shadows a healthy one.
    pub fn duplicate_healthy(&self, provider: Provider, t: f64) -> bool {
        if self
            .hosted
            .get(&provider)
            .is_some_and(|(until, fresh, _)| t >= *until || t >= *fresh)
        {
            return false;
        }
        if self.faults.get(&provider).is_some_and(|f| f.until > t) {
            return false;
        }
        if provider == Provider::Antigravity
            && self.antigravity_sample.is_none_or(|(at, available)| {
                !available || t - at >= provider::antigravity::FRESH_SECONDS
            })
        {
            return false;
        }
        true
    }

    pub fn provider_state(
        &self,
        cfg: &Config,
        provider: Provider,
        t: f64,
        settled: bool,
    ) -> ProviderState {
        if !self.shares.contains_key(&provider) {
            return ProviderState::Off;
        }
        if self.owner_paused(provider) {
            return ProviderState::Paused;
        }
        if let Some(fault) = self.faults.get(&provider) {
            if fault.until > t {
                return match fault.state {
                    FaultState::LoginRejected => ProviderState::LoginRejected,
                    FaultState::Unreachable => ProviderState::Unreachable,
                };
            }
        }
        if let Some((until, fresh, stop_at)) = self.hosted.get(&provider) {
            if t >= *until {
                return ProviderState::NoLogin;
            }
            if t >= *fresh {
                return ProviderState::Unreachable;
            }
            if *stop_at <= 0.0
                || self
                    .current(provider, Window::Week, t)
                    .is_some_and(|w| w.pct >= *stop_at)
            {
                return ProviderState::Ceiling;
            }
        } else if (!self.hosted.is_empty() && !self.alive(t))
            || self.logins.as_ref().is_some_and(|l| !l.contains(&provider))
        {
            return ProviderState::NoLogin;
        }
        if self.duplicate.contains(&provider) {
            return ProviderState::Duplicate;
        }
        if provider == Provider::Antigravity
            && self.antigravity_sample.is_none_or(|(at, available)| {
                !available || t - at >= provider::antigravity::FRESH_SECONDS
            })
        {
            return ProviderState::Unreachable;
        }
        if self.limited_until.get(&provider).copied().unwrap_or(0.0) > t
            || (provider == Provider::Codex && self.active_endpoint_limit(t))
        {
            return ProviderState::Exhausted;
        }
        if self.over_ceiling(cfg, provider, t, settled) {
            return ProviderState::Ceiling;
        }
        if self.headroom(provider, t, settled) <= 0.0 {
            return ProviderState::Exhausted;
        }
        ProviderState::Ok
    }

    /// "admin", "owner" (every shared agent paused on the device), or None.
    pub fn paused_by(&self) -> Option<&'static str> {
        if self.paused {
            return Some("admin");
        }
        if !self.shares.is_empty() && self.shares.keys().all(|p| self.owner_paused(*p)) {
            return Some("owner");
        }
        None
    }

    pub fn state(&self, cfg: &Config, t: f64) -> DonorState {
        if self.paused_by().is_some() {
            return DonorState::Paused;
        }
        if !self.alive(t) && !self.hosted.values().any(|(end, _, _)| t < *end) {
            return DonorState::Offline;
        }
        let states: Vec<ProviderState> = self
            .shares
            .keys()
            .map(|p| self.provider_state(cfg, *p, t, false))
            .collect();
        if !states.contains(&ProviderState::Ok) {
            if states.contains(&ProviderState::Duplicate)
                && states
                    .iter()
                    .all(|s| matches!(s, ProviderState::Duplicate | ProviderState::Paused))
            {
                return DonorState::Paused;
            }
            let faults = [
                (ProviderState::LoginRejected, DonorState::LoginRejected),
                (ProviderState::Unreachable, DonorState::Unreachable),
                (ProviderState::NoLogin, DonorState::NoLogin),
            ];
            if !states.is_empty()
                && states
                    .iter()
                    .all(|s| *s == ProviderState::Duplicate || faults.iter().any(|(f, _)| f == s))
            {
                // the most telling of them
                if let Some((_, d)) = faults.iter().find(|(f, _)| states.contains(f)) {
                    return *d;
                }
            }
            if states.contains(&ProviderState::Ceiling)
                && !states.contains(&ProviderState::Exhausted)
            {
                return DonorState::Ceiling; // the owner's own use, not the relay's, keeps it out
            }
            return DonorState::Exhausted;
        }
        if self.active_jobs != 0 {
            DonorState::Busy
        } else {
            DonorState::Ready
        }
    }

    pub fn eligible(&self, cfg: &Config, provider: Provider, t: f64) -> bool {
        (matches!(self.state(cfg, t), DonorState::Ready | DonorState::Busy)
            && self.provider_state(cfg, provider, t, false) == ProviderState::Ok)
            || self.probe_due(cfg, provider, t)
    }

    /// Kept out only by its usage readings, and none of them is newer than
    /// `cfg.probe_after_seconds`: the provider reports usage only in its answers, so a window
    /// that reset early (a banked reset) would otherwise keep the login out until the old
    /// window's end. One request at a time, with a growing wait while the account stays full.
    pub fn probe_due(&self, cfg: &Config, provider: Provider, t: f64) -> bool {
        if self.hosted.contains_key(&provider)
            || (provider == Provider::Codex && self.codex_polling)
            || provider == Provider::Antigravity
            || self.paused_by().is_some()
            || !self.alive(t)
            || Window::ALL.iter().any(|w| self.share(provider, *w) <= 0.0)
            || get0(&self.inflight, provider) > 0.0
            || self.limited_until.get(&provider).copied().unwrap_or(0.0) > t
            || self.probe.get(&provider).is_some_and(|(next, _)| t < *next)
        {
            return false;
        }
        if !matches!(
            self.provider_state(cfg, provider, t, true),
            ProviderState::Ceiling | ProviderState::Exhausted
        ) {
            return false;
        }
        let reads: Vec<Option<f64>> = Window::ALL
            .iter()
            .filter_map(|w| self.current(provider, *w, t).map(|w| w.read_at))
            .collect();
        !reads.is_empty()
            && reads
                .iter()
                .all(|r| r.is_some_and(|r| t - r > cfg.probe_after_seconds))
    }

    /// A request was placed here. When it is a [`Donor::probe_due`] try, the next try waits.
    pub fn note_claimed(&mut self, cfg: &Config, provider: Provider, t: f64) {
        if self.provider_state(cfg, provider, t, false) == ProviderState::Ok {
            return;
        }
        let wait = self
            .probe
            .get(&provider)
            .map_or(cfg.probe_after_seconds, |(_, w)| *w);
        self.probe.insert(
            provider,
            (t + wait, (wait * 2.0).min(PROBE_MAX_WAIT_SECONDS)),
        );
    }

    /// Kept out only by expected costs while it runs requests: their answers bring readings
    /// that may show the estimate was high, so a request may wait for it.
    pub fn eligible_soon(&self, cfg: &Config, provider: Provider, t: f64) -> bool {
        self.paused_by().is_none()
            && self.available(provider, t)
            && get0(&self.inflight, provider) > 0.0
            && self.provider_state(cfg, provider, t, true) == ProviderState::Ok
    }

    /// The donor object of `/api/state` (see docs/API.md).
    pub fn public(&self, cfg: &Config, t: f64) -> serde_json::Value {
        use serde_json::json;
        let mut providers = serde_json::Map::new();
        for (p, admin) in &self.shares {
            let mut donation = serde_json::Map::new();
            let windows = self.windows.get(p);
            let has_reading = windows.is_some_and(|w| !w.is_empty());
            for w in Window::ALL {
                let (expected, pct) = self.predicted(*p, w, t, false);
                // Where the relay stops in this window's account use: its share on top of where
                // the account stood when the relay began, or the ceiling, whichever comes first.
                let reading = self.current(*p, w, t);
                let last = windows.and_then(|windows| windows.get(&w));
                let other = match w {
                    Window::FiveHour => Window::Week,
                    Window::Week => Window::FiveHour,
                };
                let (other_used, other_pct) = self.routing_prediction(*p, other, t, true);
                let blocked_by = (reading.is_none()
                    && (other_pct.is_some_and(|pct| pct >= cfg.account_ceiling)
                        || (other_pct.is_some() && other_used >= self.share(*p, other))))
                .then_some(other.as_str());
                let missing = self.omitted_by_endpoint(*p, w, last);
                let stale = *p == Provider::Codex
                    && self.codex_polling
                    && reading.is_some_and(|w| !w.fresh_codex_reading(t));
                let base = reading.map(|w| w.base);
                let stops_at =
                    base.map(|b| py_round((b + self.share(*p, w)).min(cfg.account_ceiling), 2));
                donation.insert(
                    w.as_str().into(),
                    json!({
                        "share": self.share(*p, w),
                        "admin_share": admin.get(&w).copied().unwrap_or(0.0),
                        "owner_share": self.owner.shares.get(p).and_then(|s| s.get(&w)),
                        "donated": py_round(self.donated(*p, w, t), 2),
                        "expected": py_round(expected, 2),
                        "account_pct": pct.map(|v| py_round(v, 2)),
                        "base": base,
                        "stops_at": stops_at,
                        "account_ceiling": cfg.account_ceiling,
                        "reported_pct": reading.map(|w| w.reported_pct.unwrap_or(w.pct)),
                        "read_at": last.and_then(|w| w.read_at),
                        "reset_at": last.and_then(|w| w.reset_at),
                        "reading_source": last.map(|w| if w.endpoint { "endpoint" } else { "headers" }),
                        "blocked_by": blocked_by,
                        "not_reported": missing,
                        "stale": stale,
                        "has_reading": has_reading,
                    }),
                );
            }
            providers.insert(
                p.as_str().into(),
                json!({
                    "name": p.name(),
                    "hosted": self.hosted.contains_key(p),
                    "state": self.provider_state(cfg, *p, t, false).as_str(),
                    "donation": donation,
                    "quota": self.quota.get(p),
                    "load": self.load(*p, t).round_ties_even() as i64,
                    "inflight_tokens": get0(&self.inflight, *p).round_ties_even() as i64,
                    "used_tokens": self.tokens.get(p).copied().unwrap_or(0),
                }),
            );
        }
        json!({
            "id": self.id,
            "name": self.name,
            "state": self.state(cfg, t).as_str(),
            "paused_by": self.paused_by(),
            "providers": providers,
            "logins": self.logins.as_ref().map(|l| l.iter().map(|p| p.as_str()).collect::<Vec<_>>()),
            "used_tokens": self.used_tokens,
            "last_seen": if self.last_seen != 0.0 { Some(self.last_seen) } else { None },
            "active_jobs": self.active_jobs,
            "slots": self.slots,
            "queued": self.jobs.len(),
            "heartbeat": self.beats,
            "requests": self.requests,
        })
    }
}

/// `Donor._bound`: the best rate bound this reading gives (see tokens_per_pct), whether some
/// bound spans STRONG_POINTS points, and keep this reading as a base.
fn bound(
    samples: &mut BTreeMap<(Provider, Window), Sample>,
    provider: Provider,
    window: Window,
    w: &WindowState,
    t: f64,
) -> (f64, bool) {
    let sample = samples.entry((provider, window)).or_default();
    if sample.since != w.since
        || (sample.bases.is_empty() && sample.done.is_empty() && sample.since.is_none())
    {
        *sample = Sample {
            since: w.since,
            bases: Vec::new(),
            done: Vec::new(),
        };
    }
    let (mut best, mut strong) = (0.0f64, false);
    for (at, pct) in &sample.bases {
        let tokens = sample
            .done
            .iter()
            .filter(|(s, e, _)| s >= at && *e <= t)
            .fold(0.0, |a, (_, _, n)| a + n);
        let points = w.pct - pct + 1.0;
        if points <= 0.0 {
            continue; // Python divides by zero here (two windows begun at the same instant)
        }
        let b = tokens / points;
        if b > best {
            best = b;
        }
        strong = strong || (tokens > 0.0 && w.pct - pct >= STRONG_POINTS);
    }
    if sample.bases.last().is_none_or(|(_, last)| w.pct > *last) {
        sample.bases.push((t, w.pct)); // the first reading at each percent is the best base
        let n = sample.bases.len();
        if n > 8 {
            sample.bases.drain(..n - 8);
        }
    }
    (best, strong)
}

/// Sorts reported logins as server.py does (by name), keeping only known providers.
pub fn parse_logins(header: &str) -> Vec<Provider> {
    let mut found: Vec<Provider> = header.split(',').filter_map(Provider::parse).collect();
    found.sort_by_key(|p| p.as_str());
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use provider::antigravity::{AntigravityShareReading, FRESH_SECONDS};
    use provider::Quota;

    #[test]
    fn antigravity_usage_staleness_missing_buckets_and_early_reset() {
        let cfg = Config::default();
        let t = 1_800_000_000.0;
        let mut shares = BTreeMap::new();
        shares.insert(
            Provider::Antigravity,
            BTreeMap::from([(Window::FiveHour, 40.0), (Window::Week, 40.0)]),
        );
        let mut donor = Donor::new("d1", "Desk", "sha", t, shares);
        donor.logins = Some(vec![Provider::Antigravity]);

        // No sample yet -> Unreachable.
        assert_eq!(
            donor.provider_state(&cfg, Provider::Antigravity, t, false),
            ProviderState::Unreachable
        );

        // Partial/missing Gemini buckets -> Unreachable.
        assert!(donor.note_antigravity_usage(
            &AntigravityShareReading {
                read_at: t,
                gemini: None,
            },
            t
        ));
        assert_eq!(
            donor.provider_state(&cfg, Provider::Antigravity, t, false),
            ProviderState::Unreachable
        );

        // Fresh reading with both windows -> Ok.
        assert!(donor.note_antigravity_usage(
            &AntigravityShareReading {
                read_at: t + 1.0,
                gemini: Some(Quota {
                    primary_pct: Some(50.0),
                    primary_reset_at: Some(t + 3600.0),
                    secondary_pct: Some(20.0),
                    secondary_reset_at: Some(t + 86400.0),
                }),
            },
            t + 1.0
        ));
        assert_eq!(
            donor.provider_state(&cfg, Provider::Antigravity, t + 10.0, false),
            ProviderState::Ok
        );

        // Early reset (resetTime omitted at 0% used) starts a clean window.
        assert!(donor.note_antigravity_usage(
            &AntigravityShareReading {
                read_at: t + 20.0,
                gemini: Some(Quota {
                    primary_pct: Some(0.0),
                    primary_reset_at: None,
                    secondary_pct: Some(0.0),
                    secondary_reset_at: None,
                }),
            },
            t + 20.0
        ));
        assert_eq!(
            donor.windows[&Provider::Antigravity][&Window::FiveHour].pct,
            0.0
        );

        // Stale sample (>= FRESH_SECONDS) -> Unreachable.
        assert_eq!(
            donor.provider_state(&cfg, Provider::Antigravity, t + 20.0 + FRESH_SECONDS, false),
            ProviderState::Unreachable
        );
    }

    #[test]
    fn duplicate_provider_is_ineligible_and_pauses_only_that_provider() {
        let cfg = Config::default();
        let t = 1_750_000_000.0;
        let shares = BTreeMap::from([
            (
                Provider::Codex,
                BTreeMap::from([(Window::FiveHour, 50.0), (Window::Week, 50.0)]),
            ),
            (
                Provider::Claude,
                BTreeMap::from([(Window::FiveHour, 50.0), (Window::Week, 50.0)]),
            ),
        ]);
        let mut donor = Donor::new("d1", "Desk", "sha", t, shares);
        donor.beats = true;
        donor.last_seen = t;
        donor.logins = Some(vec![Provider::Codex, Provider::Claude]);

        // Marking Codex as duplicate keeps Claude ready and makes only Codex ineligible.
        donor.duplicate.insert(Provider::Codex);
        assert_eq!(
            donor.provider_state(&cfg, Provider::Codex, t, false),
            ProviderState::Duplicate
        );
        assert_eq!(
            donor.provider_state(&cfg, Provider::Claude, t, false),
            ProviderState::Ok
        );
        assert!(!donor.eligible(&cfg, Provider::Codex, t));
        assert!(!donor.probe_due(&cfg, Provider::Codex, t));
        assert!(donor.eligible(&cfg, Provider::Claude, t));
        assert_eq!(donor.state(&cfg, t), DonorState::Ready);

        // Marking all shared providers duplicate pauses the donor rather than reporting Exhausted.
        donor.duplicate.insert(Provider::Claude);
        assert_eq!(donor.state(&cfg, t), DonorState::Paused);
        assert!(!donor.eligible(&cfg, Provider::Claude, t));

        // Clearing duplicate immediately restores eligibility.
        donor.duplicate.clear();
        assert_eq!(donor.state(&cfg, t), DonorState::Ready);
        assert!(donor.eligible(&cfg, Provider::Codex, t));
    }
}
