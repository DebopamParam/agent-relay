//! Active reservations count against both rolling windows. A crash, lost stream
//! or absent usage report leaves the conservative debit in place.
use super::*;
use protocol::messages::Usage;

const WEEK: u64 = 7 * 86400;
const FIVE_HOURS: u64 = 18_000;
const MAX_ACTIVITY: usize = 40;

#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Ledger {
    charges: Vec<Charge>,
    pub(super) bench: BTreeMap<Provider, u64>,
    #[serde(default)]
    pub(super) account_bench: BTreeMap<String, u64>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Charge {
    peer: EndpointId,
    at: u64,
    id: String,
    tokens: u64,
    #[serde(default)]
    provider: Option<Provider>,
    #[serde(default)]
    account_id: Option<String>,
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
}

#[derive(Clone, Debug)]
pub(super) enum AccountBlock {
    Off,
    Paused,
    LoginMissing,
    LoginRejected,
    Benched(u64),
    Limited(&'static str, f64, f64),
    Duplicate(String),
}

impl AccountBlock {
    pub(super) fn state(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Paused => "paused",
            Self::LoginMissing | Self::LoginRejected => "login_needed",
            Self::Benched(_) => "benched",
            Self::Limited(_, _, _) => "limited",
            Self::Duplicate(_) => "duplicate",
        }
    }

    pub(super) fn describe(&self, provider: Provider, now_sec: u64) -> String {
        let name = provider.name();
        match self {
            Self::Off => "Not shared in this circle".into(),
            Self::Paused => "Paused in this circle".into(),
            Self::LoginMissing => format!("{name} is not signed in or quota not ready yet"),
            Self::LoginRejected => format!("{name} rejected this login — sign in again"),
            Self::Benched(until) => {
                let left = until.saturating_sub(now_sec);
                format!("{name} rate-limited (429) — retrying in {left}s")
            }
            Self::Limited(win, pct, cap) => {
                let w = if *win == "5h" { "5-hour" } else { "weekly" };
                format!("{name} {w} usage reached {pct:.0}% (cap {cap:.0}%)")
            }
            Self::Duplicate(winner) => {
                format!("Paused here because {winner} started sharing this {name} account earlier — takes over automatically if they stop")
            }
        }
    }
}

/// `<base>/circle/ledger.json`: what circles that were left had already spent, held under its
/// own lock while one circle hands it over and another takes it.
pub(super) struct Shared {
    path: std::path::PathBuf,
    _lock: std::fs::File,
}

impl Shared {
    pub fn open(base: &Paths) -> Result<Self> {
        let dir = base.home.join("circle");
        config::make_dir(&dir).map_err(storage)?;
        let lock = config::lock_file(&dir.join("ledger.lock")).map_err(storage)?;
        lock.lock().map_err(storage)?;
        Ok(Self {
            path: dir.join("ledger.json"),
            _lock: lock,
        })
    }

    /// None: nothing was carried over. A damaged file is an error, never an empty one: read as
    /// empty, it would lift the caps and 429 waits it records.
    pub fn read(&self) -> Result<Option<Ledger>> {
        config::read_state(&self.path).map_err(|e| {
            format!(
                "The usage record of your earlier circles {e}, so past spending cannot be counted. Restore {} from a backup, or delete it to count from zero.",
                self.path.display()
            )
        })
    }

    /// Adds a left circle's spending. The circle's own file may go only after this.
    pub fn add(&self, ledger: Ledger) -> Result<()> {
        let mut all = self.read()?.unwrap_or_default();
        all.merge(ledger);
        all.prune();
        if all.is_empty() {
            return Ok(());
        }
        config::write_json(&self.path, &all)
            .map_err(|_| "Cannot save this circle's usage record, so nothing was removed.".into())
    }

    pub fn remove(self) {
        // Left behind, its charges are known by their IDs and count once.
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Ledger {
    /// Takes in another record: each charge once, at its larger size, and the later waits.
    pub(super) fn merge(&mut self, other: Ledger) {
        let mut seen: HashMap<String, usize> = self
            .charges
            .iter()
            .enumerate()
            .map(|(i, c)| (c.id.clone(), i))
            .collect();
        for c in other.charges {
            match seen.get(&c.id) {
                Some(&i) => {
                    if c.tokens > self.charges[i].tokens {
                        self.charges[i] = c;
                    }
                }
                None => {
                    seen.insert(c.id.clone(), self.charges.len());
                    self.charges.push(c);
                }
            }
        }
        for (p, until) in other.bench {
            let at = self.bench.entry(p).or_default();
            *at = until.max(*at);
        }
        for (id, until) in other.account_bench {
            let at = self.account_bench.entry(id).or_default();
            *at = until.max(*at);
        }
    }

    pub(super) fn prune(&mut self) {
        let t = now();
        self.charges.retain(|c| c.at + WEEK > t);
        self.bench.retain(|_, until| *until > t);
        self.account_bench.retain(|_, until| *until > t);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.charges.is_empty() && self.bench.is_empty() && self.account_bench.is_empty()
    }

    pub(super) fn bench_until(&self, account_id: &str, p: Provider) -> Option<u64> {
        let t = now();
        let acct = self
            .account_bench
            .get(account_id)
            .copied()
            .filter(|&u| u > t);
        let legacy = (account_id == p.as_str())
            .then(|| self.bench.get(&p).copied().filter(|&u| u > t))
            .flatten();
        match (acct, legacy) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    pub(super) fn set_bench(&mut self, account_id: &str, p: Provider, until: u64) {
        self.account_bench.insert(account_id.to_string(), until);
        if account_id == p.as_str() {
            self.bench.insert(p, until);
        }
    }

    pub fn served(&self, id: EndpointId) -> u64 {
        let t = now();
        self.charges
            .iter()
            .filter(|c| c.peer == id && c.at + WEEK > t)
            .map(|c| c.tokens)
            .fold(0, u64::saturating_add)
    }

    pub(super) fn peer_stats(&self, id: EndpointId) -> Value {
        let t = now();
        let (mut tok_5h, mut tok_week, mut req_5h, mut req_week) = (0u64, 0u64, 0u64, 0u64);
        let mut last_at: Option<u64> = None;
        let mut by_p: BTreeMap<&'static str, (u64, u64, u64)> = BTreeMap::new();
        for c in &self.charges {
            if c.peer != id || c.at + WEEK <= t {
                continue;
            }
            tok_week = tok_week.saturating_add(c.tokens);
            req_week = req_week.saturating_add(1);
            last_at = Some(last_at.map_or(c.at, |prev| prev.max(c.at)));
            let in_5h = c.at + FIVE_HOURS > t;
            if in_5h {
                tok_5h = tok_5h.saturating_add(c.tokens);
                req_5h = req_5h.saturating_add(1);
            }
            if let Some(p) = c.provider {
                let e = by_p.entry(p.as_str()).or_default();
                if in_5h {
                    e.0 = e.0.saturating_add(c.tokens);
                }
                e.1 = e.1.saturating_add(c.tokens);
                e.2 = e.2.saturating_add(1);
            }
        }
        let by_provider: serde_json::Map<String, Value> = by_p
            .into_iter()
            .map(|(k, (h5, wk, rq))| {
                (
                    k.into(),
                    json!({"five_hours": h5, "week": wk, "requests": rq}),
                )
            })
            .collect();
        json!({
            "five_hours": tok_5h,
            "week": tok_week,
            "requests_5h": req_5h,
            "requests_week": req_week,
            "last_active_at": last_at,
            "by_provider": by_provider,
        })
    }

    pub(super) fn account_stats(&self, account_id: &str, p: Provider) -> (u64, u64, u64) {
        let t = now();
        let (mut tok_5h, mut tok_week, mut req_week) = (0u64, 0u64, 0u64);
        for c in &self.charges {
            if c.at + WEEK <= t {
                continue;
            }
            let matches = match c.account_id.as_deref() {
                Some(id) => id == account_id,
                None => account_id == p.as_str() && c.provider == Some(p),
            };
            if !matches {
                continue;
            }
            tok_week = tok_week.saturating_add(c.tokens);
            req_week = req_week.saturating_add(1);
            if c.at + FIVE_HOURS > t {
                tok_5h = tok_5h.saturating_add(c.tokens);
            }
        }
        (tok_5h, tok_week, req_week)
    }

    pub(super) fn circle_stats(&self) -> Value {
        let t = now();
        let (mut tok_5h, mut tok_week, mut req_5h, mut req_week) = (0u64, 0u64, 0u64, 0u64);
        let mut by_p: BTreeMap<&'static str, (u64, u64, u64)> = BTreeMap::new();
        for c in &self.charges {
            if c.at + WEEK <= t {
                continue;
            }
            tok_week = tok_week.saturating_add(c.tokens);
            req_week = req_week.saturating_add(1);
            let in_5h = c.at + FIVE_HOURS > t;
            if in_5h {
                tok_5h = tok_5h.saturating_add(c.tokens);
                req_5h = req_5h.saturating_add(1);
            }
            if let Some(p) = c.provider {
                let e = by_p.entry(p.as_str()).or_default();
                if in_5h {
                    e.0 = e.0.saturating_add(c.tokens);
                }
                e.1 = e.1.saturating_add(c.tokens);
                e.2 = e.2.saturating_add(1);
            }
        }
        let by_provider: serde_json::Map<String, Value> = by_p
            .into_iter()
            .map(|(k, (h5, wk, rq))| {
                (
                    k.into(),
                    json!({"five_hours": h5, "week": wk, "requests": rq}),
                )
            })
            .collect();
        json!({
            "five_hours": tok_5h,
            "week": tok_week,
            "requests_5h": req_5h,
            "requests_week": req_week,
            "by_provider": by_provider,
        })
    }

    fn fits(&self, peer: Option<EndpointId>, limits: Limits, cost: u64) -> bool {
        let t = now();
        let (mut short, mut week) = (cost, cost);
        for c in &self.charges {
            if peer.is_some_and(|id| id != c.peer) {
                continue;
            }
            if c.at + FIVE_HOURS > t {
                short = short.saturating_add(c.tokens);
            }
            if c.at + WEEK > t {
                week = week.saturating_add(c.tokens);
            }
        }
        short <= limits.five_hours && week <= limits.week
    }
}

pub(super) struct Reservation<'a> {
    node: &'a Node,
    peer: EndpointId,
    peer_label: String,
    id: String,
    provider: Provider,
    pub(super) account_id: String,
    account_label: String,
    pub(super) donor: Arc<Donor>,
    started: Instant,
    settled: bool,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut st = self.node.lock();
        if let Some(active) = st.runtime.active.get_mut(&self.peer) {
            *active = active.saturating_sub(1);
            if *active == 0 {
                st.runtime.active.remove(&self.peer);
            }
        }
        if let Some(active) = st.runtime.active_by_account.get_mut(&self.account_id) {
            *active = active.saturating_sub(1);
            if *active == 0 {
                st.runtime.active_by_account.remove(&self.account_id);
            }
        }
        st.runtime.in_flight.retain(|r| r.id != self.id);
        if !self.settled {
            push_activity(
                &mut st.runtime.recent_activity,
                ActivityEvent {
                    id: self.id.clone(),
                    peer: self.peer,
                    peer_label: self.peer_label.clone(),
                    provider: self.provider,
                    account_id: self.account_id.clone(),
                    account_label: self.account_label.clone(),
                    at: now(),
                    duration_ms: self.started.elapsed().as_millis() as u64,
                    input_tokens: 0,
                    output_tokens: 0,
                    tokens: 0,
                    status: "cancelled".into(),
                },
            );
        }
    }
}

fn push_activity(buf: &mut VecDeque<ActivityEvent>, ev: ActivityEvent) {
    buf.push_front(ev);
    while buf.len() > MAX_ACTIVITY {
        buf.pop_back();
    }
}

impl Reservation<'_> {
    /// Takes the charge back. Only for a request that certainly cost nothing: it never left
    /// this device, or the provider refused it outright. Everything else keeps its charge.
    pub fn release(&mut self, status: &str) -> Result<()> {
        self.settle(Usage::default(), None, status)?;
        let mut st = self.node.lock();
        self.node.update(&mut st, |r| {
            r.ledger.charges.retain(|c| c.id != self.id);
            Ok(())
        })
    }

    pub fn settle(&mut self, usage: Usage, bench: Option<u64>, status: &str) -> Result<()> {
        self.settled = true;
        let total = usage.input.saturating_add(usage.output);
        let mut st = self.node.lock();
        push_activity(
            &mut st.runtime.recent_activity,
            ActivityEvent {
                id: self.id.clone(),
                peer: self.peer,
                peer_label: self.peer_label.clone(),
                provider: self.provider,
                account_id: self.account_id.clone(),
                account_label: self.account_label.clone(),
                at: now(),
                duration_ms: self.started.elapsed().as_millis() as u64,
                input_tokens: usage.input,
                output_tokens: usage.output,
                tokens: total,
                status: status.into(),
            },
        );
        if total == 0 && bench.is_none() {
            return Ok(());
        }
        self.node.update(&mut st, |r| {
            if let Some(seconds) = bench {
                r.ledger.set_bench(
                    &self.account_id,
                    self.provider,
                    now() + seconds.clamp(5, 86400),
                );
                r.ledger.charges.retain(|c| c.id != self.id);
            } else if let Some(c) = r.ledger.charges.iter_mut().find(|c| c.id == self.id) {
                c.tokens = total;
                c.input_tokens = usage.input;
                c.output_tokens = usage.output;
            }
            Ok(())
        })
    }
}

pub(super) fn cost(provider: Provider, path: &str, bytes: usize) -> u64 {
    // Counting tokens runs no model, so there is no output to allow for.
    if path
        .split('?')
        .next()
        .is_some_and(|p| p.ends_with("/count_tokens"))
    {
        return bytes as u64;
    }
    // Charge canonical bytes as input plus an output allowance. Codex has no
    // configurable output cap in the Responses subscription API.
    bytes as u64
        + if provider == Provider::Codex {
            128_000
        } else {
            8192
        }
}

impl Node {
    fn local_account_block(
        &self,
        st: &State,
        account_id: &str,
        p: Provider,
        primary: bool,
        donor: Option<&Donor>,
    ) -> Option<AccountBlock> {
        let cfg = st.record.account_cfg(account_id, p, primary);
        if !cfg.enabled {
            return Some(AccountBlock::Off);
        }
        if cfg.paused {
            return Some(AccountBlock::Paused);
        }
        if let Some(until) = st.record.ledger.bench_until(account_id, p) {
            return Some(AccountBlock::Benched(until));
        }
        let Some(d) = donor else {
            return Some(AccountBlock::LoginMissing);
        };
        if let Some((win, pct, cap)) = d.limited_at(p, cfg.stop_at_5h, cfg.stop_at_week) {
            return Some(AccountBlock::Limited(win, pct, cap));
        }
        if !st.runtime.ready_accounts.iter().any(|id| id == account_id) {
            if d.is_rejected(p) {
                return Some(AccountBlock::LoginRejected);
            }
            return Some(AccountBlock::LoginMissing);
        }
        None
    }

    /// Returns the winning peer's display name if another active approved peer in this circle
    /// started sharing the same underlying account earlier and is currently healthy.
    pub(super) fn duplicate_winner(
        &self,
        st: &State,
        account_id: &str,
        p: Provider,
        primary: bool,
        donor: Option<&Donor>,
    ) -> Option<String> {
        if st.record.paused {
            return None;
        }
        let cfg = st.record.account_cfg(account_id, p, primary);
        if !cfg.enabled || cfg.paused {
            return None;
        }
        let identity = donor
            .map(|d| d.logins.identity(p))
            .or_else(|| {
                st.runtime
                    .candidates
                    .iter()
                    .find(|c| c.id() == account_id)
                    .map(|c| c.identity.clone())
            })
            .unwrap_or_default();
        let tag = account_tag(&st.record.circle, p, &identity)?;
        let local_healthy = self
            .local_account_block(st, account_id, p, primary, donor)
            .is_none();
        let local_since = st
            .runtime
            .sharing_since
            .get(account_id)
            .copied()
            .unwrap_or_else(now);

        let mut contenders: Vec<(bool, u64, String, Option<String>)> = Vec::new();
        if local_healthy {
            contenders.push((false, local_since, self.endpoint.id().to_string(), None));
        }
        for (peer_id, peer) in &st.record.peers {
            if !peer.approved {
                continue;
            }
            let Some(live) = st.runtime.live.get(peer_id).filter(|l| {
                l.remote_approved && l.at.elapsed() < IO && l.conn.close_reason().is_none()
            }) else {
                continue;
            };
            for claim in &live.claims {
                if claim.provider == p && claim.tag == tag && claim.healthy {
                    let label = if peer.label.is_empty() {
                        peer_id.to_string().chars().take(12).collect()
                    } else {
                        peer.label.clone()
                    };
                    contenders.push((false, claim.since, peer_id.to_string(), Some(label)));
                }
            }
        }
        if contenders.is_empty() {
            return None;
        }
        contenders.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
        contenders
            .into_iter()
            .next()
            .and_then(|(_, _, _, winner)| winner)
    }

    /// Builds privacy-preserving account claims for the heartbeat so peers can arbitrate
    /// duplicate shared accounts without exchanging raw emails.
    pub(super) fn local_claims(&self, st: &State) -> Vec<AccountClaim> {
        if st.record.paused {
            return Vec::new();
        }
        let mut entries: Vec<(bool, Provider, String)> = Vec::new();
        for p in Provider::ALL {
            entries.push((true, p, p.as_str().to_string()));
        }
        for c in &st.runtime.candidates {
            if !c.primary {
                let id = c.id();
                if !entries.iter().any(|(_, _, e)| e == &id) {
                    entries.push((false, c.folder.provider, id));
                }
            }
        }
        for (id, cfg) in &st.record.accounts {
            if cfg.enabled && !entries.iter().any(|(_, _, e)| e == id) {
                entries.push((id == cfg.provider.as_str(), cfg.provider, id.clone()));
            }
        }
        let mut claims = Vec::new();
        for (primary, p, aid) in entries {
            let cfg = st.record.account_cfg(&aid, p, primary);
            if !cfg.enabled || cfg.paused {
                continue;
            }
            let donor = self.donor_for(&aid);
            let identity = donor
                .as_ref()
                .map(|d| d.logins.identity(p))
                .or_else(|| {
                    st.runtime
                        .candidates
                        .iter()
                        .find(|c| c.id() == aid)
                        .map(|c| c.identity.clone())
                })
                .unwrap_or_default();
            let Some(tag) = account_tag(&st.record.circle, p, &identity) else {
                continue;
            };
            let healthy = self
                .local_account_block(st, &aid, p, primary, donor.as_deref())
                .is_none();
            if !healthy {
                continue;
            }
            let since = st
                .runtime
                .sharing_since
                .get(&aid)
                .copied()
                .unwrap_or_else(now);
            claims.push(AccountClaim {
                provider: p,
                tag,
                since,
                healthy,
            });
            if claims.len() >= 24 {
                break;
            }
        }
        claims
    }

    pub(super) fn account_block(
        &self,
        st: &State,
        account_id: &str,
        p: Provider,
        primary: bool,
        donor: Option<&Donor>,
    ) -> Option<AccountBlock> {
        if let Some(block) = self.local_account_block(st, account_id, p, primary, donor) {
            return Some(block);
        }
        if let Some(winner) = self.duplicate_winner(st, account_id, p, primary, donor) {
            return Some(AccountBlock::Duplicate(winner));
        }
        None
    }

    /// Eligible enabled accounts for `p`, ordered by fewest active requests then lowest weekly usage.
    pub(super) fn eligible_accounts(
        &self,
        st: &State,
        p: Provider,
    ) -> Vec<(String, Arc<Donor>, String)> {
        let mut entries: Vec<(bool, String)> = Vec::new();
        entries.push((true, p.as_str().to_string()));
        for c in &st.runtime.candidates {
            if c.folder.provider == p && !c.primary {
                let id = c.id();
                if !entries.iter().any(|(_, existing)| existing == &id) {
                    entries.push((false, id));
                }
            }
        }
        for (id, cfg) in &st.record.accounts {
            if cfg.provider == p && cfg.enabled && !entries.iter().any(|(_, e)| e == id) {
                entries.push((id == p.as_str(), id.clone()));
            }
        }
        let mut ready: Vec<(u32, u32, bool, String, Arc<Donor>, String)> = Vec::new();
        for (primary, id) in entries {
            let Some(donor) = self.donor_for(&id) else {
                continue;
            };
            if self
                .account_block(st, &id, p, primary, Some(&donor))
                .is_some()
            {
                continue;
            }
            let active = st.runtime.active_by_account.get(&id).copied().unwrap_or(0);
            let weekly_pct = donor
                .quota_snapshot(p)
                .get("secondary_pct")
                .and_then(Value::as_f64)
                .map(|v| (v.clamp(0.0, 100.0) * 10.0) as u32)
                .unwrap_or(0);
            let label = self.account_label(st, &id, p);
            ready.push((active, weekly_pct, !primary, id, donor, label));
        }
        ready.sort_by(|a, b| (a.0, a.1, a.2, &a.3).cmp(&(b.0, b.1, b.2, &b.3)));
        ready
            .into_iter()
            .map(|(_, _, _, id, donor, label)| (id, donor, label))
            .collect()
    }

    pub(super) fn offering_providers(&self, st: &State) -> Vec<Provider> {
        if st.record.paused {
            return Vec::new();
        }
        Provider::ALL
            .iter()
            .copied()
            .filter(|&p| !self.eligible_accounts(st, p).is_empty())
            .collect()
    }

    fn peer_can_fit(&self, st: &State, id: EndpointId, cost: u64) -> bool {
        let r = &st.record;
        let Some(friend) = r.peers.get(&id) else {
            return false;
        };
        let member_ok = if friend.custom_limits {
            r.ledger.fits(Some(id), friend.limits, cost)
        } else {
            true
        };
        !r.paused
            && friend.approved
            && friend.may_consume
            && member_ok
            && r.ledger.fits(None, r.limits, cost)
    }

    pub(super) fn offers(&self, st: &State, id: EndpointId) -> Vec<Provider> {
        Provider::ALL
            .iter()
            .copied()
            .filter(|&p| {
                self.peer_can_fit(st, id, cost(p, "", 1))
                    && !self.eligible_accounts(st, p).is_empty()
            })
            .collect()
    }

    /// Explains why no providers are currently offered to an approved consuming friend.
    pub(super) fn offer_reason(&self, st: &State, id: EndpointId) -> Option<String> {
        let r = &st.record;
        let friend = r.peers.get(&id)?;
        if !friend.approved || !friend.may_consume {
            return None;
        }
        if !self.offers(st, id).is_empty() {
            return None;
        }
        if r.paused {
            return Some("Circle sharing is paused".into());
        }
        let any_enabled = Provider::ALL.iter().any(|&p| {
            r.account_cfg(p.as_str(), p, true).enabled
                || r.accounts.values().any(|a| a.provider == p && a.enabled)
        });
        if !any_enabled {
            return Some("No accounts enabled for sharing".into());
        }
        let min_cost = cost(Provider::Claude, "", 1);
        if friend.custom_limits && !r.ledger.fits(Some(id), friend.limits, min_cost) {
            return Some("Member's custom token cap reached".into());
        }
        if !r.ledger.fits(None, r.limits, min_cost) {
            return Some("Circle pool token cap reached".into());
        }
        let now_sec = now();
        let mut reasons = Vec::new();
        for p in Provider::ALL {
            let mut ids: Vec<(bool, String)> = vec![(true, p.as_str().to_string())];
            for c in &st.runtime.candidates {
                if c.folder.provider == p && !c.primary {
                    ids.push((false, c.id()));
                }
            }
            for (primary, aid) in ids {
                let cfg = r.account_cfg(&aid, p, primary);
                if !cfg.enabled {
                    continue;
                }
                let donor = self.donor_for(&aid);
                if let Some(block) = self.account_block(st, &aid, p, primary, donor.as_deref()) {
                    reasons.push(block.describe(p, now_sec));
                }
            }
        }
        reasons
            .into_iter()
            .next()
            .or_else(|| Some("No shared logins ready".into()))
    }

    pub(super) fn reserve_account(
        &self,
        conn: &Connection,
        p: Provider,
        tokens: u64,
        exclude: &[String],
    ) -> Result<Reservation<'_>> {
        let mut st = self.lock();
        let peer = conn.remote_id();
        if !st.current(conn) || !self.peer_can_fit(&st, peer, tokens) {
            return Err("Busy".into());
        }
        let Some((account_id, donor, account_label)) = self
            .eligible_accounts(&st, p)
            .into_iter()
            .find(|(aid, _, _)| !exclude.iter().any(|x| x == aid))
        else {
            return Err("Busy".into());
        };
        let peer_label = st
            .record
            .peers
            .get(&peer)
            .map(|f| {
                if f.label.is_empty() {
                    peer.to_string().chars().take(12).collect()
                } else {
                    f.label.clone()
                }
            })
            .unwrap_or_else(|| peer.to_string().chars().take(12).collect());
        let id = protocol::RequestId::random().to_string();
        let started_at = now();
        self.update(&mut st, |r| {
            r.ledger.charges.retain(|c| c.at + WEEK > started_at);
            if r.ledger.charges.len() >= 50_000 {
                return Err("Ledger full".into());
            }
            r.ledger.charges.push(Charge {
                peer,
                at: started_at,
                id: id.clone(),
                tokens,
                provider: Some(p),
                account_id: Some(account_id.clone()),
                input_tokens: 0,
                output_tokens: 0,
            });
            Ok(())
        })?;
        *st.runtime.active.entry(peer).or_default() += 1;
        *st.runtime
            .active_by_account
            .entry(account_id.clone())
            .or_default() += 1;
        st.runtime.in_flight.push(ActiveRequest {
            id: id.clone(),
            peer,
            peer_label: peer_label.clone(),
            provider: p,
            account_id: account_id.clone(),
            account_label: account_label.clone(),
            started_at,
        });
        Ok(Reservation {
            node: self,
            peer,
            peer_label,
            id,
            provider: p,
            account_id,
            account_label,
            donor,
            started: Instant::now(),
            settled: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_windows_and_friend_debits_are_independent() {
        let peer = SecretKey::generate().public();
        let other = SecretKey::generate().public();
        let limits = Limits {
            five_hours: 100,
            week: 150,
            slots: 2,
        };
        let mut ledger = Ledger::default();
        for (id, age, tokens) in [
            (peer, 10, 50),
            (other, 10, 40),
            (peer, 19000, 60),
            (other, WEEK + 1, 500),
        ] {
            ledger.charges.push(Charge {
                peer: id,
                at: now() - age,
                id: protocol::new_request_id(),
                tokens,
                provider: Some(Provider::Codex),
                account_id: Some("codex".into()),
                input_tokens: tokens,
                output_tokens: 0,
            });
        }
        assert!(ledger.fits(Some(peer), limits, 40));
        assert!(!ledger.fits(Some(peer), limits, 41)); // Weekly balance is binding.
        assert!(ledger.fits(Some(other), limits, 60));
        assert!(!ledger.fits(Some(other), limits, 61)); // Five-hour balance is binding.
        assert!(!ledger.fits(None, limits, 1));
    }
}
