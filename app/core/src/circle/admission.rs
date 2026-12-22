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

    #[cfg(test)]
    pub fn served(&self, id: EndpointId) -> u64 {
        self.totals().peer(&id).week
    }

    /// Everything a page shows of the rolling windows, in one pass over the charges.
    pub(super) fn totals(&self) -> Totals<'_> {
        self.totals_at(now())
    }

    fn totals_at(&self, t: u64) -> Totals<'_> {
        let mut all = Totals::default();
        for c in &self.charges {
            if c.at + WEEK <= t {
                continue;
            }
            let short = c.at + FIVE_HOURS > t;
            all.circle.add(c, short);
            all.peers.entry(c.peer).or_default().add(c, short);
            // A charge from before accounts had IDs was the primary login's.
            let account = c.account_id.as_deref();
            if let Some(id) = account.or_else(|| c.provider.map(Provider::as_str)) {
                all.accounts.entry(id).or_default().add(c, short);
            }
        }
        all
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

/// What was spent within the rolling windows. No sum overflows: each stops at its largest.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Spent {
    pub five_hours: u64,
    pub week: u64,
    pub requests_5h: u64,
    pub requests_week: u64,
    /// When the last request started.
    pub last_at: Option<u64>,
    /// Tokens in five hours, tokens in the week, and requests in the week.
    providers: BTreeMap<&'static str, (u64, u64, u64)>,
}

impl Spent {
    /// A charge within the week, and within the last five hours too when `short`.
    fn add(&mut self, c: &Charge, short: bool) {
        let (tokens, request) = if short { (c.tokens, 1) } else { (0, 0) };
        self.week = self.week.saturating_add(c.tokens);
        self.five_hours = self.five_hours.saturating_add(tokens);
        self.requests_week += 1;
        self.requests_5h += request;
        self.last_at = self.last_at.max(Some(c.at));
        if let Some(p) = c.provider {
            let e = self.providers.entry(p.as_str()).or_default();
            e.0 = e.0.saturating_add(tokens);
            e.1 = e.1.saturating_add(c.tokens);
            e.2 += 1;
        }
    }

    /// Whether `cost` more stays within `limits`, as [`Ledger::fits`].
    fn fits(&self, limits: Limits, cost: u64) -> bool {
        self.five_hours.saturating_add(cost) <= limits.five_hours
            && self.week.saturating_add(cost) <= limits.week
    }

    pub fn by_provider(&self) -> Value {
        self.providers
            .iter()
            .map(|(p, (short, week, requests))| {
                (
                    p.to_string(),
                    json!({"five_hours": short, "week": week, "requests": requests}),
                )
            })
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    pub fn to_json(&self) -> Value {
        json!({
            "five_hours": self.five_hours,
            "week": self.week,
            "requests_5h": self.requests_5h,
            "requests_week": self.requests_week,
            "by_provider": self.by_provider(),
        })
    }
}

/// [`Spent`] of the whole circle, of each friend and of each account.
#[derive(Default)]
pub(super) struct Totals<'a> {
    pub circle: Spent,
    peers: HashMap<EndpointId, Spent>,
    accounts: HashMap<&'a str, Spent>,
}

impl Totals<'_> {
    pub fn peer(&self, id: &EndpointId) -> Spent {
        self.peers.get(id).cloned().unwrap_or_default()
    }

    pub fn account(&self, id: &str) -> Spent {
        self.accounts.get(id).cloned().unwrap_or_default()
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

/// The accounts that may serve `p`, the primary login first; the bool says which that is.
fn account_ids(st: &State, p: Provider) -> Vec<(bool, String)> {
    let mut ids = vec![(true, p.as_str().to_string())];
    let found = st
        .runtime
        .candidates
        .iter()
        .filter(|c| c.folder.provider == p && !c.primary)
        .map(|c| (false, c.id()));
    let saved = st
        .record
        .accounts
        .iter()
        .filter(|(_, cfg)| cfg.provider == p && cfg.enabled)
        .map(|(id, _)| (id == p.as_str(), id.clone()));
    for entry in found.chain(saved) {
        if !ids.iter().any(|(_, id)| *id == entry.1) {
            ids.push(entry);
        }
    }
    ids
}

/// The accounts as they are at one moment, each checked once however often it is asked for.
/// Holds on to the state, so it lives no longer than the lock.
pub(super) struct Accounts<'a> {
    node: &'a Node,
    st: &'a State,
    seen: HashMap<String, (Option<Arc<Donor>>, Option<AccountBlock>)>,
}

impl<'a> Accounts<'a> {
    pub fn new(node: &'a Node, st: &'a State) -> Self {
        Accounts {
            node,
            st,
            seen: HashMap::new(),
        }
    }

    /// Who serves this account, and why it cannot right now (None: it can).
    pub fn check(
        &mut self,
        id: &str,
        p: Provider,
        primary: bool,
    ) -> &(Option<Arc<Donor>>, Option<AccountBlock>) {
        let (node, st) = (self.node, self.st);
        self.seen.entry(id.to_string()).or_insert_with(|| {
            let donor = node.donor_for(id);
            let block = node.account_block(st, id, p, primary, donor.as_deref());
            (donor, block)
        })
    }

    /// The agents with at least one account that can serve, as [`Node::eligible_accounts`].
    pub fn ready(&mut self) -> Vec<Provider> {
        Provider::ALL
            .into_iter()
            .filter(|&p| {
                account_ids(self.st, p)
                    .iter()
                    .any(|(primary, id)| matches!(self.check(id, p, *primary), (Some(_), None)))
            })
            .collect()
    }
}

/// The agents among `ready` that a friend may use now, within their own limits and the
/// circle's.
pub(super) fn offers_of(
    r: &Record,
    id: EndpointId,
    ready: &[Provider],
    spent: &Totals,
) -> Vec<Provider> {
    let friend = r.peers.get(&id).filter(|p| p.approved && p.may_consume);
    let Some(friend) = friend.filter(|_| !r.paused) else {
        return Vec::new();
    };
    let own = friend.custom_limits.then(|| spent.peer(&id));
    ready
        .iter()
        .copied()
        .filter(|&p| {
            let cost = cost(p, "", 1);
            own.as_ref().is_none_or(|s| s.fits(friend.limits, cost))
                && spent.circle.fits(r.limits, cost)
        })
        .collect()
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
        // Only a friend's claim can win, and most of the time nobody claims anything: look for
        // one before reading the login, since the caller holds the state lock.
        let claims: Vec<_> = st
            .record
            .peers
            .iter()
            .filter(|(_, peer)| peer.approved)
            .filter_map(|(id, peer)| Some((id, peer, st.runtime.live.get(id)?)))
            .filter(|(_, _, l)| l.remote_approved && l.fresh())
            .flat_map(|(id, peer, l)| l.claims.iter().map(move |c| (id, peer, c)))
            .filter(|(_, _, c)| c.provider == p && c.healthy)
            .collect();
        if claims.is_empty() {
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
        let (since, id, peer) = claims
            .into_iter()
            .filter(|(_, _, c)| c.tag == tag)
            .map(|(id, peer, c)| (c.since, id.to_string(), peer))
            .min_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)))?;
        // This device competes only while the login works here. The earlier start wins.
        let local_healthy = self
            .local_account_block(st, account_id, p, primary, donor)
            .is_none();
        let local_since = st
            .runtime
            .sharing_since
            .get(account_id)
            .copied()
            .unwrap_or_else(now);
        if local_healthy && (local_since, self.endpoint.id().to_string()) < (since, id.clone()) {
            return None;
        }
        Some(if !peer.label.is_empty() {
            peer.label.clone()
        } else if let Some(remote) = peer.remote_name.as_deref().filter(|n| !n.is_empty()) {
            remote.into()
        } else {
            id.chars().take(12).collect()
        })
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
        let mut ready: Vec<(u32, u32, bool, String, Arc<Donor>, String)> = Vec::new();
        for (primary, id) in account_ids(st, p) {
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

    /// What this device offers a friend, for the friend to hear.
    pub(super) fn offers(&self, st: &State, id: EndpointId) -> Vec<Provider> {
        let r = &st.record;
        let consumes = |p: &Peer| p.approved && p.may_consume;
        if r.paused || !r.peers.get(&id).is_some_and(consumes) {
            return Vec::new();
        }
        offers_of(r, id, &Accounts::new(self, st).ready(), &r.ledger.totals())
    }

    /// Explains why no providers are currently offered to an approved consuming friend.
    /// `offers` is what [`offers_of`] gave for them.
    pub(super) fn offer_reason(
        &self,
        st: &State,
        id: EndpointId,
        offers: &[Provider],
        accounts: &mut Accounts,
        spent: &Totals,
    ) -> Option<String> {
        let r = &st.record;
        let friend = r.peers.get(&id)?;
        if !friend.approved || !friend.may_consume || !offers.is_empty() {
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
        if friend.custom_limits && !spent.peer(&id).fits(friend.limits, min_cost) {
            return Some("Member's custom token cap reached".into());
        }
        if !spent.circle.fits(r.limits, min_cost) {
            return Some("Circle pool token cap reached".into());
        }
        for p in Provider::ALL {
            let mut ids: Vec<(bool, String)> = vec![(true, p.as_str().to_string())];
            for c in &st.runtime.candidates {
                if c.folder.provider == p && !c.primary {
                    ids.push((false, c.id()));
                }
            }
            for (primary, aid) in ids {
                if !r.account_cfg(&aid, p, primary).enabled {
                    continue;
                }
                if let (_, Some(block)) = accounts.check(&aid, p, primary) {
                    return Some(block.describe(p, now()));
                }
            }
        }
        Some("No shared logins ready".into())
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
                if !f.label.is_empty() {
                    f.label.clone()
                } else if let Some(remote) = f.remote_name.as_deref().filter(|n| !n.is_empty()) {
                    remote.into()
                } else {
                    peer.to_string().chars().take(12).collect()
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

    /// One pass gives exactly what a pass per friend, per account and per agent gives, up to
    /// the second a charge leaves a window.
    #[test]
    fn one_pass_adds_up_every_window_to_the_second() {
        let t = 10 * WEEK;
        let peers: Vec<_> = (0..3).map(|_| SecretKey::generate().public()).collect();
        let ages = [
            0,
            FIVE_HOURS - 1,
            FIVE_HOURS,
            FIVE_HOURS + 1,
            WEEK - 1,
            WEEK,
            WEEK + 1,
        ];
        let accounts = [
            (Some(Provider::Codex), Some("codex")),
            (Some(Provider::Codex), Some("work")),
            // Before accounts had IDs, and before charges named their agent.
            (Some(Provider::Codex), None),
            (Some(Provider::Claude), None),
            (None, None),
        ];
        let mut ledger = Ledger::default();
        for age in ages {
            for (n, peer) in peers.iter().enumerate() {
                for (m, (provider, account)) in accounts.into_iter().enumerate() {
                    ledger.charges.push(Charge {
                        peer: *peer,
                        at: t - age,
                        id: format!("{age}-{n}-{m}"),
                        tokens: 1 + age * 7 + (n * 11 + m) as u64,
                        provider,
                        account_id: account.map(String::from),
                        input_tokens: 0,
                        output_tokens: 0,
                    });
                }
            }
        }
        let expect = |of: &dyn Fn(&Charge) -> bool| {
            let within = |window: u64| {
                let of = ledger.charges.iter().filter(|c| of(c) && t - c.at < window);
                (of.clone().map(|c| c.tokens).sum(), of.count() as u64)
            };
            let ((five_hours, requests_5h), (week, requests_week)) =
                (within(FIVE_HOURS), within(WEEK));
            (five_hours, week, requests_5h, requests_week)
        };
        let got = |s: &Spent| (s.five_hours, s.week, s.requests_5h, s.requests_week);
        let all = ledger.totals_at(t);
        assert_eq!(got(&all.circle), expect(&|_| true));
        assert_eq!(
            all.circle.requests_5h,
            2 * 15,
            "a charge of exactly 5 h is out"
        );
        assert_eq!(
            all.circle.requests_week,
            5 * 15,
            "and one of exactly a week"
        );
        assert_eq!(all.circle.last_at, Some(t));
        for peer in &peers {
            let spent = all.peer(peer);
            assert_eq!(got(&spent), expect(&|c| c.peer == *peer));
            for p in [Provider::Codex, Provider::Claude] {
                let (five, week, _, requests) =
                    expect(&|c| c.peer == *peer && c.provider == Some(p));
                assert_eq!(
                    spent.by_provider()[p.as_str()],
                    json!({"five_hours": five, "week": week, "requests": requests})
                );
            }
            assert_eq!(spent.by_provider().as_object().unwrap().len(), 2);
        }
        for (id, p) in [
            ("codex", Provider::Codex),
            ("claude", Provider::Claude),
            ("work", Provider::Codex),
        ] {
            let of = |c: &Charge| match c.account_id.as_deref() {
                Some(account) => account == id,
                None => id == p.as_str() && c.provider == Some(p),
            };
            assert_eq!(got(&all.account(id)), expect(&of), "{id}");
        }
        let stranger = SecretKey::generate().public();
        assert_eq!(all.peer(&stranger), Spent::default());
        assert_eq!(all.account("other"), Spent::default());

        // The page offers exactly what a reservation would be granted.
        let left = all.circle.five_hours + 100;
        let limits = |five_hours, week| Limits {
            five_hours,
            week,
            slots: 0,
        };
        assert!(all.circle.fits(limits(left, u64::MAX), 100));
        assert!(!all.circle.fits(limits(left, u64::MAX), 101));
        assert!(!all.circle.fits(limits(u64::MAX, all.circle.week), 1));

        // A sum that no longer fits its number stops there.
        ledger.charges[0].tokens = u64::MAX;
        assert_eq!(ledger.totals_at(t).circle.week, u64::MAX);
        assert!(!ledger.totals_at(t).circle.fits(Limits::default(), 1));
    }
}
